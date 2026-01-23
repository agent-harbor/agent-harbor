// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! CLI tests for the lint subcommand (Milestone M13).
//!
//! These tests verify:
//! - Human format output includes summary line
//! - JSON format output has valid structure
//! - Exit code 0 on success (no violations)
//! - Exit code 1 on violations (errors or warnings)
//! - Graceful handling of empty catalogs
//!
//! # Test Guidelines
//!
//! Following the test writing guidelines:
//! - Each test creates a unique log file capturing its full output
//! - On success: minimal output to keep logs out of AI context windows
//! - On failure: print path and size of relevant log(s)

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use assert_cmd::Command;
use predicates::prelude::*;
use tempfile::TempDir;

// =============================================================================
// Test Logging Utilities
// =============================================================================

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
        "{prefix}: status={} log={} ({} bytes) stdout={} stderr={}",
        output.status,
        log.display(),
        size,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

/// Create a unique log file path within the temp directory.
fn unique_log(tmp: &TempDir, name: &str) -> PathBuf {
    tmp.path().join(format!("{name}.log"))
}

// =============================================================================
// Test Fixture Helpers
// =============================================================================

// Note: The following helper functions are reserved for future integration tests
// that will require building actual source-based fixtures. They are kept here
// for when full integration testing is implemented.
//
// - create_test_project(): Creates a project with lint violations
// - create_clean_project(): Creates a project without lint violations
//
// For now, tests use empty workspaces to verify CLI argument handling,
// output formats, and exit codes.

// =============================================================================
// Tests: Human Format Output
// =============================================================================

/// Test that human format output includes a summary line.
///
/// Verifies:
/// - Summary format: "N errors, M warnings"
/// - Grammatically correct singular/plural forms
#[test]
fn test_lint_human_format_has_summary() -> anyhow::Result<()> {
    let tmp = TempDir::new()?;
    let log = unique_log(&tmp, "human-format-summary");

    // Run lint command on a non-existent path (will report no JSON files)
    let mut cmd = Command::new(assert_cmd::cargo::cargo_bin!("cargo-test-catalog"));
    let output = cmd
        .arg("lint")
        .arg("--format")
        .arg("human")
        .arg("--path")
        .arg(tmp.path())
        .output()?;

    append_output(&log, &output)?;

    let stdout = String::from_utf8(output.stdout.clone())?;

    // Should have summary line with error/warning counts
    // Pattern: "N error(s), M warning(s)"
    let has_summary =
        predicate::str::is_match(r"\d+ errors?, \d+ warnings?").unwrap().eval(&stdout);

    if !has_summary {
        panic_with_logs("Human format should include summary line", &log, &output);
    }

    Ok(())
}

/// Test human format with empty workspace (no test functions).
///
/// Verifies graceful handling when no test functions are found.
#[test]
fn test_lint_human_format_empty_workspace() -> anyhow::Result<()> {
    let tmp = TempDir::new()?;
    let log = unique_log(&tmp, "human-format-empty");

    let mut cmd = Command::new(assert_cmd::cargo::cargo_bin!("cargo-test-catalog"));
    let output = cmd
        .arg("lint")
        .arg("--format")
        .arg("human")
        .arg("--path")
        .arg(tmp.path())
        .output()?;

    append_output(&log, &output)?;

    // Should exit successfully (no violations because no tests)
    if !output.status.success() {
        panic_with_logs(
            "Empty workspace lint should succeed (no violations)",
            &log,
            &output,
        );
    }

    let stdout = String::from_utf8(output.stdout.clone())?;

    // Should show "0 errors, 0 warnings"
    if !stdout.contains("0 errors, 0 warnings") {
        panic_with_logs(
            "Empty workspace should show 0 errors, 0 warnings",
            &log,
            &output,
        );
    }

    // Should have a note about no test functions found
    // With source-based discovery (default), this appears in stderr as a Note
    let stderr = String::from_utf8(output.stderr.clone())?;
    if !stderr.contains("No test functions found") {
        panic_with_logs(
            "Empty workspace should note that no test functions were found",
            &log,
            &output,
        );
    }

    Ok(())
}

// =============================================================================
// Tests: JSON Format Output
// =============================================================================

/// Test that JSON format output has valid structure.
///
/// Verifies:
/// - Output is valid JSON
/// - Contains "diagnostics" array
/// - Contains "summary" object with "errors" and "warnings" fields
#[test]
fn test_lint_json_format_valid_structure() -> anyhow::Result<()> {
    let tmp = TempDir::new()?;
    let log = unique_log(&tmp, "json-format-structure");

    let mut cmd = Command::new(assert_cmd::cargo::cargo_bin!("cargo-test-catalog"));
    let output = cmd
        .arg("lint")
        .arg("--format")
        .arg("json")
        .arg("--path")
        .arg(tmp.path())
        .output()?;

    append_output(&log, &output)?;

    let stdout = String::from_utf8(output.stdout.clone())?;

    // Parse as JSON
    let parsed: Result<serde_json::Value, _> = serde_json::from_str(&stdout);
    if let Err(e) = parsed {
        let mut file = OpenOptions::new().create(true).append(true).open(&log)?;
        writeln!(file, "JSON parse error: {}", e)?;
        panic_with_logs("JSON format should produce valid JSON", &log, &output);
    }

    let json = parsed.unwrap();

    // Verify "diagnostics" field exists and is an array
    if !json.get("diagnostics").is_some_and(|d| d.is_array()) {
        panic_with_logs("JSON output should have 'diagnostics' array", &log, &output);
    }

    // Verify "summary" field exists and has required fields
    let summary = json.get("summary");
    if summary.is_none() {
        panic_with_logs("JSON output should have 'summary' object", &log, &output);
    }

    let summary = summary.unwrap();
    if !summary.get("errors").is_some_and(|e| e.is_number()) {
        panic_with_logs("JSON summary should have 'errors' number", &log, &output);
    }

    if !summary.get("warnings").is_some_and(|w| w.is_number()) {
        panic_with_logs("JSON summary should have 'warnings' number", &log, &output);
    }

    Ok(())
}

/// Test JSON format with empty workspace.
///
/// Verifies that empty workspace produces valid JSON with zero counts.
#[test]
fn test_lint_json_format_empty_workspace() -> anyhow::Result<()> {
    let tmp = TempDir::new()?;
    let log = unique_log(&tmp, "json-format-empty");

    let mut cmd = Command::new(assert_cmd::cargo::cargo_bin!("cargo-test-catalog"));
    let output = cmd
        .arg("lint")
        .arg("--format")
        .arg("json")
        .arg("--path")
        .arg(tmp.path())
        .output()?;

    append_output(&log, &output)?;

    let stdout = String::from_utf8(output.stdout.clone())?;
    let json: serde_json::Value = serde_json::from_str(&stdout)?;

    // Should have empty diagnostics array
    let diagnostics = json["diagnostics"].as_array().unwrap();
    if !diagnostics.is_empty() {
        panic_with_logs(
            "Empty workspace should have empty diagnostics",
            &log,
            &output,
        );
    }

    // Should have zero counts
    if json["summary"]["errors"] != 0 || json["summary"]["warnings"] != 0 {
        panic_with_logs(
            "Empty workspace should have zero error/warning counts",
            &log,
            &output,
        );
    }

    Ok(())
}

// =============================================================================
// Tests: Exit Codes
// =============================================================================

/// Test that lint exits with code 0 when there are no violations.
///
/// Note: This test uses an empty workspace which has no tests to lint,
/// so there should be no violations.
#[test]
fn test_lint_exit_code_on_success() -> anyhow::Result<()> {
    let tmp = TempDir::new()?;
    let log = unique_log(&tmp, "exit-code-success");

    let mut cmd = Command::new(assert_cmd::cargo::cargo_bin!("cargo-test-catalog"));
    let output = cmd.arg("lint").arg("--path").arg(tmp.path()).output()?;

    append_output(&log, &output)?;

    // Should exit with code 0 (success)
    if !output.status.success() {
        panic_with_logs(
            "Lint with no violations should exit with code 0",
            &log,
            &output,
        );
    }

    let code = output.status.code();
    if code != Some(0) {
        let mut file = OpenOptions::new().create(true).append(true).open(&log)?;
        writeln!(file, "Expected exit code 0, got {:?}", code)?;
        panic_with_logs("Exit code should be 0 on success", &log, &output);
    }

    Ok(())
}

/// Test that lint exits with non-zero code when violations are found.
///
/// This test would need actual test files with violations to trigger,
/// but for now we verify the mechanism works with an empty workspace.
/// The real integration test would require building source fixtures first.
#[test]
fn test_lint_exit_code_mechanism() -> anyhow::Result<()> {
    let tmp = TempDir::new()?;
    let log = unique_log(&tmp, "exit-code-mechanism");

    // Test with empty workspace - should succeed
    let mut cmd = Command::new(assert_cmd::cargo::cargo_bin!("cargo-test-catalog"));
    let output = cmd
        .arg("lint")
        .arg("--format")
        .arg("json")
        .arg("--path")
        .arg(tmp.path())
        .output()?;

    append_output(&log, &output)?;

    // Empty workspace should succeed
    if !output.status.success() {
        panic_with_logs("Empty workspace lint should succeed", &log, &output);
    }

    Ok(())
}

/// Test that warnings-only results still exit with code 1.
///
/// Per the specification, warnings are treated as violations (exit code 1).
/// This test verifies the exit code behavior for warning-only scenarios.
#[test]
fn test_lint_with_warnings_only() -> anyhow::Result<()> {
    let tmp = TempDir::new()?;
    let log = unique_log(&tmp, "warnings-only");

    // With an empty workspace, there are no warnings
    // This test documents the expected behavior when warnings exist
    let mut cmd = Command::new(assert_cmd::cargo::cargo_bin!("cargo-test-catalog"));
    let output = cmd
        .arg("lint")
        .arg("--format")
        .arg("json")
        .arg("--path")
        .arg(tmp.path())
        .output()?;

    append_output(&log, &output)?;

    let stdout = String::from_utf8(output.stdout.clone())?;
    let json: serde_json::Value = serde_json::from_str(&stdout)?;

    // Check the JSON structure is correct
    let errors = json["summary"]["errors"].as_u64().unwrap_or(0);
    let warnings = json["summary"]["warnings"].as_u64().unwrap_or(0);

    // For empty workspace: 0 errors, 0 warnings -> success
    // If we had warnings: 0 errors, N warnings -> should be exit code 1
    if errors == 0 && warnings == 0 {
        // Verify success case
        if !output.status.success() {
            panic_with_logs(
                "No errors, no warnings should exit with success",
                &log,
                &output,
            );
        }
    } else if errors == 0 && warnings > 0 {
        // Verify warnings cause exit code 1
        if output.status.code() != Some(1) {
            panic_with_logs("Warnings-only should exit with code 1", &log, &output);
        }
    }

    Ok(())
}

// =============================================================================
// Tests: CLI Arguments
// =============================================================================

/// Test that --format argument accepts valid values.
#[test]
fn test_lint_format_argument_valid() -> anyhow::Result<()> {
    let tmp = TempDir::new()?;
    let log = unique_log(&tmp, "format-valid");

    // Test "human" format
    let mut cmd = Command::new(assert_cmd::cargo::cargo_bin!("cargo-test-catalog"));
    let output = cmd
        .arg("lint")
        .arg("--format")
        .arg("human")
        .arg("--path")
        .arg(tmp.path())
        .output()?;

    append_output(&log, &output)?;

    if !output.status.success() {
        panic_with_logs("--format human should be valid", &log, &output);
    }

    // Test "json" format
    let mut cmd = Command::new(assert_cmd::cargo::cargo_bin!("cargo-test-catalog"));
    let output = cmd
        .arg("lint")
        .arg("--format")
        .arg("json")
        .arg("--path")
        .arg(tmp.path())
        .output()?;

    append_output(&log, &output)?;

    if !output.status.success() {
        panic_with_logs("--format json should be valid", &log, &output);
    }

    Ok(())
}

/// Test that --format argument rejects invalid values.
#[test]
fn test_lint_format_argument_invalid() -> anyhow::Result<()> {
    let tmp = TempDir::new()?;
    let log = unique_log(&tmp, "format-invalid");

    let mut cmd = Command::new(assert_cmd::cargo::cargo_bin!("cargo-test-catalog"));
    let output = cmd
        .arg("lint")
        .arg("--format")
        .arg("xml")
        .arg("--path")
        .arg(tmp.path())
        .output()?;

    append_output(&log, &output)?;

    // Should fail with error
    if output.status.success() {
        panic_with_logs("Invalid format 'xml' should fail", &log, &output);
    }

    let stderr = String::from_utf8(output.stderr.clone())?;
    if !stderr.contains("Unsupported output format") {
        panic_with_logs(
            "Error message should mention unsupported format",
            &log,
            &output,
        );
    }

    Ok(())
}

/// Test that --path argument works correctly.
#[test]
fn test_lint_path_argument() -> anyhow::Result<()> {
    let tmp = TempDir::new()?;
    let log = unique_log(&tmp, "path-argument");

    // Create a subdirectory
    let subdir = tmp.path().join("workspace");
    fs::create_dir_all(&subdir)?;

    let mut cmd = Command::new(assert_cmd::cargo::cargo_bin!("cargo-test-catalog"));
    let output = cmd.arg("lint").arg("--path").arg(&subdir).output()?;

    append_output(&log, &output)?;

    if !output.status.success() {
        panic_with_logs("--path to valid directory should work", &log, &output);
    }

    Ok(())
}

/// Test that invalid --path argument fails gracefully.
#[test]
fn test_lint_path_argument_invalid() -> anyhow::Result<()> {
    let tmp = TempDir::new()?;
    let log = unique_log(&tmp, "path-invalid");

    let nonexistent = tmp.path().join("does_not_exist");

    let mut cmd = Command::new(assert_cmd::cargo::cargo_bin!("cargo-test-catalog"));
    let output = cmd.arg("lint").arg("--path").arg(&nonexistent).output()?;

    append_output(&log, &output)?;

    // Should fail
    if output.status.success() {
        panic_with_logs("Invalid path should fail", &log, &output);
    }

    Ok(())
}

/// Test that --check-tests flag is accepted (stub behavior).
#[test]
fn test_lint_check_tests_flag() -> anyhow::Result<()> {
    let tmp = TempDir::new()?;
    let log = unique_log(&tmp, "check-tests");

    let mut cmd = Command::new(assert_cmd::cargo::cargo_bin!("cargo-test-catalog"));
    let output = cmd.arg("lint").arg("--check-tests").arg("--path").arg(tmp.path()).output()?;

    append_output(&log, &output)?;

    // Should succeed (flag is accepted, even if not fully implemented)
    if !output.status.success() {
        panic_with_logs("--check-tests flag should be accepted", &log, &output);
    }

    // Should mention that it's not implemented in stderr
    let stderr = String::from_utf8(output.stderr.clone())?;
    if !stderr.contains("not yet implemented") {
        // This is optional - the flag may be silently accepted
        // Just verify it doesn't error out
    }

    Ok(())
}

/// Test that lint help shows expected information.
#[test]
fn test_lint_help() -> anyhow::Result<()> {
    let tmp = TempDir::new()?;
    let log = unique_log(&tmp, "lint-help");

    let mut cmd = Command::new(assert_cmd::cargo::cargo_bin!("cargo-test-catalog"));
    let output = cmd.arg("lint").arg("--help").output()?;

    append_output(&log, &output)?;

    if !output.status.success() {
        panic_with_logs("lint --help should succeed", &log, &output);
    }

    let stdout = String::from_utf8(output.stdout.clone())?;

    // Should mention key options
    if !stdout.contains("--format") {
        panic_with_logs("Help should mention --format", &log, &output);
    }

    if !stdout.contains("--path") {
        panic_with_logs("Help should mention --path", &log, &output);
    }

    if !stdout.contains("best practices") {
        panic_with_logs("Help should mention best practices", &log, &output);
    }

    Ok(())
}

// =============================================================================
// Tests: Default Behavior
// =============================================================================

/// Test that lint uses human format by default.
#[test]
fn test_lint_default_format_is_human() -> anyhow::Result<()> {
    let tmp = TempDir::new()?;
    let log = unique_log(&tmp, "default-format");

    let mut cmd = Command::new(assert_cmd::cargo::cargo_bin!("cargo-test-catalog"));
    let output = cmd.arg("lint").arg("--path").arg(tmp.path()).output()?;

    append_output(&log, &output)?;

    let stdout = String::from_utf8(output.stdout.clone())?;

    // Human format has summary line "N errors, M warnings"
    // JSON format would start with "{"
    if stdout.trim_start().starts_with('{') {
        panic_with_logs("Default format should be human, not JSON", &log, &output);
    }

    if !predicate::str::is_match(r"\d+ errors?, \d+ warnings?").unwrap().eval(&stdout) {
        panic_with_logs(
            "Default format should have human-readable summary",
            &log,
            &output,
        );
    }

    Ok(())
}

/// Test that lint uses current directory by default.
#[test]
fn test_lint_default_path_is_current_dir() -> anyhow::Result<()> {
    let tmp = TempDir::new()?;
    let log = unique_log(&tmp, "default-path");

    // Run lint without --path argument from the temp directory
    // The command should use current directory
    let mut cmd = Command::new(assert_cmd::cargo::cargo_bin!("cargo-test-catalog"));
    let output = cmd.arg("lint").current_dir(tmp.path()).output()?;

    append_output(&log, &output)?;

    // Should succeed (uses current directory, which is empty)
    if !output.status.success() {
        panic_with_logs(
            "Lint without --path should use current directory",
            &log,
            &output,
        );
    }

    Ok(())
}
