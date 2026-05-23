// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use ah_domain_types::{RunEverywhereOutcome, RunEverywhereRequest};
use anyhow::{Context, Result};
use assert_cmd::Command;
use predicates::prelude::*;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use tempfile::TempDir;

/// Append stdout/stderr to the provided log file for post-mortem debugging.
fn append_output(log: &Path, output: &std::process::Output) -> Result<()> {
    let mut file = OpenOptions::new().create(true).append(true).open(log)?;
    file.write_all(b"\n--- stdout ---\n")?;
    file.write_all(&output.stdout)?;
    file.write_all(b"\n--- stderr ---\n")?;
    file.write_all(&output.stderr)?;
    Ok(())
}

/// Panic with the log path and size attached for quick navigation.
fn panic_with_logs(prefix: &str, log: &Path, output: &std::process::Output) -> ! {
    let size = fs::metadata(log).map(|m| m.len()).unwrap_or(0);
    panic!(
        "{prefix}: status={} log={} ({} bytes) stderr={}",
        output.status,
        log.display(),
        size,
        String::from_utf8_lossy(&output.stderr)
    );
}

fn unique_log(tmp: &TempDir, name: &str) -> PathBuf {
    tmp.path().join(format!("{name}.log"))
}

/// Verifies that the `exec` subcommand emits a JSON request and outcome to stdout,
/// confirming correct serialization of host selectors and execution results.
#[test]
fn exec_emits_request_and_outcome() -> Result<()> {
    let tmp = TempDir::new()?;
    let log_path = unique_log(&tmp, "exec");

    let mut cmd = Command::new(assert_cmd::cargo::cargo_bin!("ah-fleetctl"));
    let output = cmd
        .arg("--fleet")
        .arg("demo")
        .arg("--mock-exec=true")
        .arg("--log-file")
        .arg(&log_path)
        .arg("--log-format")
        .arg("json")
        .arg("exec")
        .arg("--host")
        .arg("demo-1")
        .arg("--")
        .arg("echo")
        .arg("hi")
        .output()?;

    if !output.status.success() {
        panic_with_logs("exec command failed", &log_path, &output);
    }
    append_output(&log_path, &output)?;

    let stdout = String::from_utf8(output.stdout)?;
    let mut lines = stdout.lines();
    let req: RunEverywhereRequest =
        serde_json::from_str(lines.next().context("missing request line")?)?;
    let outcome: RunEverywhereOutcome =
        serde_json::from_str(lines.next().context("missing outcome line")?)?;

    assert_eq!(req.selectors.hosts, vec!["demo-1"]);
    assert_eq!(outcome.results.len(), 1);
    let result = &outcome.results[0];
    assert_eq!(result.host.name, "demo-1");
    assert!(result.stdout.as_deref().unwrap_or_default().contains("mock exec"));

    Ok(())
}

/// Verifies that configuration precedence follows the order: CLI flags > environment variables > repo config,
/// ensuring flags can override env vars and env vars can override repo-level settings.
#[test]
fn config_precedence_respects_flag_over_env_over_repo() -> Result<()> {

    let tmp = TempDir::new()?;
    let repo = tmp.path().join("repo");
    fs::create_dir_all(repo.join(".agents"))?;
    fs::write(
        repo.join(".agents").join("config.toml"),
        r#"
            [fleetctl]
            default-fleet = "repo"
            mock-exec = false
        "#,
    )?;

    // Env layer flips mock-exec to true.
    let env_log = unique_log(&tmp, "precedence-env");
    let mut env_cmd = Command::new(assert_cmd::cargo::cargo_bin!("ah-fleetctl"));
    let env_output = env_cmd
        .env("AH_FLEETCTL__MOCK_EXEC", "true")
        .arg("--repo")
        .arg(&repo)
        .arg("--log-file")
        .arg(&env_log)
        .arg("exec")
        .arg("--host")
        .arg("repo-host")
        .arg("--")
        .arg("ls")
        .output()?;
    if !env_output.status.success() {
        panic_with_logs("env precedence run failed", &env_log, &env_output);
    }
    append_output(&env_log, &env_output)?;
    let stdout = String::from_utf8(env_output.stdout)?;
    let outcome_line = stdout.lines().nth(1).context("missing outcome line for env precedence")?;
    let outcome: RunEverywhereOutcome = serde_json::from_str(outcome_line)?;
    assert!(
        outcome.results[0].stdout.is_some(),
        "env override should enable mock exec"
    );

    // CLI flag flips back to false (real execution), overriding env.
    // With real execution, the command actually runs and produces output.
    let cli_log = unique_log(&tmp, "precedence-cli");
    let mut cli_cmd = Command::new(assert_cmd::cargo::cargo_bin!("ah-fleetctl"));
    let cli_output = cli_cmd
        .env("AH_FLEETCTL__MOCK_EXEC", "true")
        .arg("--repo")
        .arg(&repo)
        .arg("--mock-exec=false")
        .arg("--log-file")
        .arg(&cli_log)
        .arg("exec")
        .arg("--host")
        .arg("repo-host")
        .arg("--")
        .arg("echo")
        .arg("real-exec-test")
        .output()?;
    if !cli_output.status.success() {
        panic_with_logs("cli override run failed", &cli_log, &cli_output);
    }
    append_output(&cli_log, &cli_output)?;
    let stdout = String::from_utf8(cli_output.stdout)?;
    let outcome_line = stdout.lines().nth(1).context("missing outcome line for cli override")?;
    let outcome: RunEverywhereOutcome = serde_json::from_str(outcome_line)?;
    // Real execution should produce actual output, not mock output
    let result_stdout = outcome.results[0].stdout.as_deref().unwrap_or("");
    assert!(
        result_stdout.contains("real-exec-test"),
        "CLI flag --mock-exec=false should enable real exec; expected 'real-exec-test' in stdout, got: {result_stdout}"
    );
    assert!(
        !result_stdout.contains("mock exec"),
        "Real exec should not contain mock text"
    );

    Ok(())
}

/// Verifies that setting the `RUST_LOG` environment variable to `debug` causes
/// debug-level log entries to appear in the JSON log output.
#[test]
fn logging_honors_rust_log_override() -> Result<()> {
    let tmp = TempDir::new()?;
    let log_path = unique_log(&tmp, "logging");

    let mut cmd = Command::new(assert_cmd::cargo::cargo_bin!("ah-fleetctl"));
    let output = cmd
        .env("RUST_LOG", "debug")
        .arg("--log-file")
        .arg(&log_path)
        .arg("--log-format")
        .arg("json")
        .arg("enroll")
        .arg("--name")
        .arg("debugger")
        .arg("--os")
        .arg("linux")
        .output()?;

    if !output.status.success() {
        panic_with_logs("logging run failed", &log_path, &output);
    }
    append_output(&log_path, &output)?;

    let log_contents = fs::read_to_string(&log_path)?;
    assert!(
        log_contents.contains("\"level\":\"DEBUG\"")
            || log_contents.contains("\"level\":\"debug\""),
        "expected debug logs when RUST_LOG=debug, got: {log_contents}"
    );

    Ok(())
}

/// Verifies that invoking `exec` without required arguments produces a clap usage error
/// with exit code 2 and stderr containing usage instructions.
#[test]
fn missing_command_yields_clap_error() -> Result<()> {
    let tmp = TempDir::new()?;
    let log_path = unique_log(&tmp, "missing-command");

    let mut cmd = Command::new(assert_cmd::cargo::cargo_bin!("ah-fleetctl"));
    let output = cmd.arg("--log-file").arg(&log_path).arg("exec").output()?;

    append_output(&log_path, &output)?;

    assert_eq!(output.status.code(), Some(2));
    let stderr = String::from_utf8(output.stderr)?;
    assert!(
        predicate::str::contains("COMMAND")
            .or(predicate::str::contains("Usage"))
            .eval(&stderr),
        "expected clap usage error, got: {stderr}"
    );

    Ok(())
}
