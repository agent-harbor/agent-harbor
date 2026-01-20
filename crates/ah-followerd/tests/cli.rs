// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use ah_domain_types::OperatingSystem;
use ah_followerd::EnrollmentRecord;
use anyhow::Result;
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

/// Verifies that the enroll command outputs a valid JSON EnrollmentRecord
/// with name, os, and tag values correctly set from CLI arguments.
#[test]
fn enroll_outputs_record_with_overrides() -> Result<()> {
    let tmp = TempDir::new()?;
    let log = unique_log(&tmp, "enroll");

    let mut cmd = Command::new(assert_cmd::cargo::cargo_bin!("ah-followerd"));
    let output = cmd
        .arg("--name")
        .arg("f1")
        .arg("--os")
        .arg("linux")
        .arg("--tag")
        .arg("role=build")
        .arg("--log-file")
        .arg(&log)
        .arg("--log-format")
        .arg("json")
        .output()?;

    if !output.status.success() {
        panic_with_logs("followerd enroll failed", &log, &output);
    }
    append_output(&log, &output)?;

    let stdout = String::from_utf8(output.stdout)?;
    let record: EnrollmentRecord = serde_json::from_str(stdout.trim())?;
    assert_eq!(record.host.name, "f1");
    assert_eq!(record.host.os, OperatingSystem::Linux);
    assert_eq!(record.host.tags.len(), 1);
    assert_eq!(record.host.tags[0].key, "role");
    assert_eq!(record.host.tags[0].value, "build");

    Ok(())
}

/// Verifies that configuration precedence is CLI > env var > repo config file.
#[test]
fn config_precedence_prefers_cli_over_env_over_repo() -> Result<()> {
    let tmp = TempDir::new()?;
    let repo = tmp.path().join("repo");
    fs::create_dir_all(repo.join(".agents"))?;
    fs::write(
        repo.join(".agents").join("config.toml"),
        r#"
            [fleetctl]
            default-fleet = "repo"

            [[fleet-followers]]
            fleet = "repo"
            [[fleet-followers.followers]]
            name = "repo-host"
            os = "linux"

            [[fleet-followers]]
            fleet = "env"
            [[fleet-followers.followers]]
            name = "env-host"
            os = "macos"

            [[fleet-followers]]
            fleet = "cli"
            [[fleet-followers.followers]]
            name = "cli-host"
            os = "windows"
        "#,
    )?;

    // Env selects env fleet.
    let env_log = unique_log(&tmp, "precedence-env");
    let mut env_cmd = Command::new(assert_cmd::cargo::cargo_bin!("ah-followerd"));
    let env_output = env_cmd
        .env("AH_FLEETCTL__DEFAULT_FLEET", "env")
        .arg("--repo")
        .arg(&repo)
        .arg("--log-file")
        .arg(&env_log)
        .arg("--log-format")
        .arg("json")
        .output()?;
    if !env_output.status.success() {
        panic_with_logs("env precedence followerd", &env_log, &env_output);
    }
    append_output(&env_log, &env_output)?;
    let stdout = String::from_utf8(env_output.stdout)?;
    let record: EnrollmentRecord = serde_json::from_str(stdout.trim())?;
    assert_eq!(record.host.name, "env-host");
    assert_eq!(record.host.os, OperatingSystem::Macos);

    // CLI overrides env.
    let cli_log = unique_log(&tmp, "precedence-cli");
    let mut cli_cmd = Command::new(assert_cmd::cargo::cargo_bin!("ah-followerd"));
    let cli_output = cli_cmd
        .env("AH_FLEETCTL__DEFAULT_FLEET", "env")
        .arg("--repo")
        .arg(&repo)
        .arg("--fleet")
        .arg("cli")
        .arg("--log-file")
        .arg(&cli_log)
        .arg("--log-format")
        .arg("json")
        .output()?;
    if !cli_output.status.success() {
        panic_with_logs("cli precedence followerd", &cli_log, &cli_output);
    }
    append_output(&cli_log, &cli_output)?;
    let stdout = String::from_utf8(cli_output.stdout)?;
    let record: EnrollmentRecord = serde_json::from_str(stdout.trim())?;
    assert_eq!(record.host.name, "cli-host");
    assert_eq!(record.host.os, OperatingSystem::Windows);

    Ok(())
}

/// Verifies that providing an invalid OS value (e.g., "plan9") results in
/// a clap validation error and exit code 2.
#[test]
fn invalid_os_yields_clap_error_and_exit_2() -> Result<()> {
    let tmp = TempDir::new()?;
    let log = unique_log(&tmp, "invalid-os");

    let mut cmd = Command::new(assert_cmd::cargo::cargo_bin!("ah-followerd"));
    let output = cmd.arg("--os").arg("plan9").arg("--log-file").arg(&log).output()?;

    append_output(&log, &output)?;
    assert_eq!(output.status.code(), Some(2));
    let stderr = String::from_utf8(output.stderr)?;
    assert!(
        predicate::str::contains("unsupported os")
            .or(predicate::str::contains("error"))
            .eval(&stderr)
    );

    Ok(())
}
