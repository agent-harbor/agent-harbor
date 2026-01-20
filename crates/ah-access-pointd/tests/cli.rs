// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use ah_access_pointd::FleetInventory;
use ah_domain_types::OperatingSystem;
use anyhow::Result;
use assert_cmd::Command;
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

/// Verifies that CLI arguments take precedence over environment variables and config file
/// settings when selecting the fleet for inventory output.
#[test]
fn inventory_respects_config_precedence() -> Result<()> {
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

    let log = unique_log(&tmp, "inventory-precedence");
    let mut cmd = Command::new(assert_cmd::cargo::cargo_bin!("ah-access-pointd"));
    let output = cmd
        .env("AH_FLEETCTL__DEFAULT_FLEET", "env")
        .arg("--repo")
        .arg(&repo)
        .arg("--fleet")
        .arg("cli")
        .arg("--log-file")
        .arg(&log)
        .arg("--log-format")
        .arg("json")
        .output()?;

    if !output.status.success() {
        panic_with_logs("access-pointd inventory failed", &log, &output);
    }
    append_output(&log, &output)?;

    let stdout = String::from_utf8(output.stdout)?;
    let inventory: FleetInventory = serde_json::from_str(stdout.trim())?;
    assert_eq!(inventory.fleet, "cli");
    assert_eq!(inventory.hosts.len(), 1);
    assert_eq!(inventory.hosts[0].name, "cli-host");
    assert_eq!(inventory.hosts[0].os, OperatingSystem::Windows);

    Ok(())
}

/// Verifies that the RUST_LOG environment variable is honored to enable debug-level logging.
#[test]
fn logging_uses_rust_log_override() -> Result<()> {
    let tmp = TempDir::new()?;
    let log = unique_log(&tmp, "inventory-logging");

    let mut cmd = Command::new(assert_cmd::cargo::cargo_bin!("ah-access-pointd"));
    let output = cmd
        .env("RUST_LOG", "debug")
        .arg("--log-file")
        .arg(&log)
        .arg("--log-format")
        .arg("json")
        .output()?;

    if !output.status.success() {
        panic_with_logs("access-pointd logging failed", &log, &output);
    }
    append_output(&log, &output)?;

    let log_contents = fs::read_to_string(&log)?;
    assert!(
        log_contents.contains("\"level\":\"DEBUG\"")
            || log_contents.contains("\"level\":\"debug\""),
        "expected debug logs when RUST_LOG=debug"
    );

    Ok(())
}
