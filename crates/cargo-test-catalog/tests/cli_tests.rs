// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! CLI tests for cargo-test-catalog.
//!
//! These tests verify the command-line interface behavior including help output,
//! version display, and error handling for unknown commands.

use assert_cmd::Command;
use predicates::prelude::*;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use tempfile::TempDir;

/// Append stdout/stderr to the provided log file for post-mortem debugging.
fn append_output(log: &Path, output: &std::process::Output) -> anyhow::Result<()> {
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

/// Create a unique log file path within the temp directory.
fn unique_log(tmp: &TempDir, name: &str) -> PathBuf {
    tmp.path().join(format!("{name}.log"))
}

/// Verifies that --help flag exits with code 0 and shows usage information.
#[test]
fn test_cli_help_exits_success() -> anyhow::Result<()> {
    let tmp = TempDir::new()?;
    let log = unique_log(&tmp, "help");

    let mut cmd = Command::new(assert_cmd::cargo::cargo_bin!("cargo-test-catalog"));
    let output = cmd.arg("--help").output()?;

    append_output(&log, &output)?;

    if !output.status.success() {
        panic_with_logs("--help should exit with success", &log, &output);
    }

    let stdout = String::from_utf8(output.stdout)?;

    // Verify the help output contains expected content
    assert!(
        predicate::str::contains("test catalog").eval(&stdout),
        "help should mention 'test catalog', got: {stdout}"
    );
    assert!(
        predicate::str::contains("build").eval(&stdout),
        "help should mention 'build' subcommand, got: {stdout}"
    );
    assert!(
        predicate::str::contains("list").eval(&stdout),
        "help should mention 'list' subcommand, got: {stdout}"
    );
    assert!(
        predicate::str::contains("export").eval(&stdout),
        "help should mention 'export' subcommand, got: {stdout}"
    );
    assert!(
        predicate::str::contains("lint").eval(&stdout),
        "help should mention 'lint' subcommand, got: {stdout}"
    );

    Ok(())
}

/// Verifies that --version shows the package version from Cargo.toml.
#[test]
fn test_cli_version_shows_crate_version() -> anyhow::Result<()> {
    let tmp = TempDir::new()?;
    let log = unique_log(&tmp, "version");

    let mut cmd = Command::new(assert_cmd::cargo::cargo_bin!("cargo-test-catalog"));
    let output = cmd.arg("--version").output()?;

    append_output(&log, &output)?;

    if !output.status.success() {
        panic_with_logs("--version should exit with success", &log, &output);
    }

    let stdout = String::from_utf8(output.stdout)?;

    // The version should contain the crate name and version number
    assert!(
        predicate::str::contains("cargo-test-catalog").eval(&stdout),
        "version should contain crate name, got: {stdout}"
    );

    // Check for the version number pattern (e.g., 0.1.0)
    // The workspace version is 0.1.0 as seen in root Cargo.toml
    assert!(
        predicate::str::is_match(r"\d+\.\d+\.\d+").unwrap().eval(&stdout),
        "version should contain version number (x.y.z format), got: {stdout}"
    );

    Ok(())
}

/// Verifies that an unknown subcommand exits with an error code.
#[test]
fn test_cli_unknown_command_exits_error() -> anyhow::Result<()> {
    let tmp = TempDir::new()?;
    let log = unique_log(&tmp, "unknown-command");

    let mut cmd = Command::new(assert_cmd::cargo::cargo_bin!("cargo-test-catalog"));
    let output = cmd.arg("nonexistent-subcommand").output()?;

    append_output(&log, &output)?;

    // Unknown subcommands should exit with a non-zero status
    assert!(
        !output.status.success(),
        "unknown subcommand should exit with error, got status: {}",
        output.status
    );

    // Clap typically exits with code 2 for usage errors
    assert_eq!(
        output.status.code(),
        Some(2),
        "unknown subcommand should exit with code 2"
    );

    let stderr = String::from_utf8(output.stderr)?;

    // The error message should indicate an invalid or unrecognized subcommand
    assert!(
        predicate::str::contains("error")
            .or(predicate::str::contains("invalid"))
            .or(predicate::str::contains("unrecognized"))
            .eval(&stderr.to_lowercase()),
        "stderr should indicate an error, got: {stderr}"
    );

    Ok(())
}

/// Verifies that stub subcommands print their "not yet implemented" message and exit successfully.
///
/// Note: The `build` subcommand is implemented and tested in `build_tests.rs`.
/// Note: The `export` subcommand is implemented and tested in `export_tests.rs`.
/// Note: The `list` subcommand is implemented and tested in `list_tests.rs`.
#[test]
fn test_subcommands_print_not_implemented() -> anyhow::Result<()> {
    let tmp = TempDir::new()?;

    // Test each stub subcommand (excluding `build`, `export`, and `list` which are now implemented)
    let subcommands = ["lint"];

    for subcmd in subcommands {
        let log = unique_log(&tmp, &format!("stub-{subcmd}"));

        let mut cmd = Command::new(assert_cmd::cargo::cargo_bin!("cargo-test-catalog"));
        let output = cmd.arg(subcmd).output()?;

        append_output(&log, &output)?;

        if !output.status.success() {
            panic_with_logs(&format!("{subcmd} should exit with success"), &log, &output);
        }

        let stdout = String::from_utf8(output.stdout)?;

        assert!(
            predicate::str::contains("not yet implemented").eval(&stdout),
            "{subcmd} should print 'not yet implemented', got: {stdout}"
        );

        assert!(
            predicate::str::contains(subcmd).eval(&stdout),
            "{subcmd} output should mention the subcommand name, got: {stdout}"
        );
    }

    Ok(())
}

/// Verifies that subcommand help is accessible via `<subcommand> --help`.
#[test]
fn test_subcommand_help_is_accessible() -> anyhow::Result<()> {
    let tmp = TempDir::new()?;

    let subcommands_with_descriptions = [
        ("build", "scan"),
        ("list", "filter"),
        ("export", "format"),
        ("lint", "best practices"),
    ];

    for (subcmd, expected_content) in subcommands_with_descriptions {
        let log = unique_log(&tmp, &format!("help-{subcmd}"));

        let mut cmd = Command::new(assert_cmd::cargo::cargo_bin!("cargo-test-catalog"));
        let output = cmd.arg(subcmd).arg("--help").output()?;

        append_output(&log, &output)?;

        if !output.status.success() {
            panic_with_logs(
                &format!("{subcmd} --help should exit with success"),
                &log,
                &output,
            );
        }

        let stdout = String::from_utf8(output.stdout)?;

        assert!(
            predicate::str::contains(expected_content).eval(&stdout.to_lowercase()),
            "{subcmd} help should mention '{expected_content}', got: {stdout}"
        );
    }

    Ok(())
}
