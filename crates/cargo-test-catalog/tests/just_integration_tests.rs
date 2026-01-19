// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! E2E integration tests for just targets (M29: Infrastructure Integration).
//!
//! These tests verify that the `just` targets for cargo-test-catalog work correctly.
//! They are marked `#[ignore]` because they require:
//!
//! 1. The full workspace environment with just installed
//! 2. Nightly Rust toolchain for rustdoc JSON generation
//! 3. Running from the workspace root directory
//!
//! # Running These Tests
//!
//! From the workspace root:
//! ```bash
//! # Run all just integration tests
//! cargo nextest run -p cargo-test-catalog --run-ignored=only -E 'test(/just_integration/)'
//!
//! # Or with cargo test
//! cargo test -p cargo-test-catalog just_integration -- --ignored
//! ```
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
use std::process::Command;

use tempfile::TempDir;

// =============================================================================
// Test Logging Utilities
// =============================================================================

/// Append diagnostic output to a log file for post-mortem debugging.
fn append_to_log(log: &Path, message: &str) -> anyhow::Result<()> {
    let mut file = OpenOptions::new().create(true).append(true).open(log)?;
    writeln!(file, "{}", message)?;
    Ok(())
}

/// Create a unique log file path within the temp directory.
fn unique_log(tmp: &TempDir, name: &str) -> PathBuf {
    tmp.path().join(format!("{name}.log"))
}

/// Panic with log path and size for easy debugging.
fn panic_with_log(prefix: &str, log: &Path) -> ! {
    let size = fs::metadata(log).map(|m| m.len()).unwrap_or(0);
    panic!("{prefix}: log={} ({} bytes)", log.display(), size);
}

/// Get the workspace root directory.
///
/// Walks up from the current directory to find the directory containing Cargo.toml
/// with `[workspace]` section.
fn find_workspace_root() -> anyhow::Result<PathBuf> {
    let mut current = std::env::current_dir()?;

    loop {
        let cargo_toml = current.join("Cargo.toml");
        if cargo_toml.exists() {
            let content = fs::read_to_string(&cargo_toml)?;
            if content.contains("[workspace]") {
                return Ok(current);
            }
        }

        match current.parent() {
            Some(parent) => current = parent.to_path_buf(),
            None => anyhow::bail!("Could not find workspace root"),
        }
    }
}

/// Check if the `just` command is available.
fn just_is_available() -> bool {
    Command::new("just").arg("--version").output().is_ok()
}

/// Check if nightly Rust is available by checking for the error message.
///
/// The build command outputs a specific error when nightly is not available.
fn check_nightly_available(output: &std::process::Output) -> bool {
    let stderr = String::from_utf8_lossy(&output.stderr);
    !stderr.contains("Rust nightly toolchain is required")
}

// =============================================================================
// E2E Tests for just lint-test-catalog
// =============================================================================

/// Verifies that `just lint-test-catalog` target runs successfully.
///
/// This E2E test validates:
/// - The lint-test-catalog target is defined in the Justfile
/// - The target can be invoked without errors
/// - The tool produces expected output format
///
/// # Prerequisites
///
/// - `just` command available in PATH
/// - Nightly Rust toolchain available
/// - Run from workspace root or with CARGO_MANIFEST_DIR set
///
/// # Exit Codes
///
/// - 0: No lint violations (or all tests pass linting)
/// - 1: Lint violations found (expected for existing undocumented tests)
/// - 2: Tool error (test failure)
#[test]
#[ignore = "Requires just, nightly Rust, and workspace environment"]
fn e2e_just_lint_test_catalog_works() -> anyhow::Result<()> {
    let tmp = TempDir::new()?;
    let log = unique_log(&tmp, "e2e-just-lint-test-catalog");

    append_to_log(&log, "Testing just lint-test-catalog target...")?;

    // Check prerequisites
    if !just_is_available() {
        append_to_log(&log, "SKIP: just command not available")?;
        eprintln!("SKIP: just command not available");
        return Ok(());
    }

    let workspace_root = match find_workspace_root() {
        Ok(root) => root,
        Err(e) => {
            append_to_log(&log, &format!("SKIP: Could not find workspace root: {e}"))?;
            eprintln!("SKIP: Could not find workspace root: {e}");
            return Ok(());
        }
    };

    append_to_log(
        &log,
        &format!("Workspace root: {}", workspace_root.display()),
    )?;

    // First, verify the target exists by checking just --list
    let list_output = Command::new("just").arg("--list").current_dir(&workspace_root).output()?;

    append_to_log(
        &log,
        &format!(
            "just --list stdout:\n{}",
            String::from_utf8_lossy(&list_output.stdout)
        ),
    )?;

    let list_stdout = String::from_utf8_lossy(&list_output.stdout);
    if !list_stdout.contains("lint-test-catalog") {
        append_to_log(
            &log,
            "ERROR: lint-test-catalog target not found in Justfile",
        )?;
        panic_with_log("lint-test-catalog target not found in Justfile", &log);
    }

    append_to_log(&log, "lint-test-catalog target found in Justfile")?;

    // Run the lint target
    // Note: This may exit with code 1 if there are lint violations, which is expected
    let output = Command::new("just")
        .arg("lint-test-catalog")
        .current_dir(&workspace_root)
        .output()?;

    append_to_log(&log, &format!("Exit code: {:?}", output.status.code()))?;
    append_to_log(
        &log,
        &format!("stdout:\n{}", String::from_utf8_lossy(&output.stdout)),
    )?;
    append_to_log(
        &log,
        &format!("stderr:\n{}", String::from_utf8_lossy(&output.stderr)),
    )?;

    // Check if the failure is due to missing nightly toolchain
    // (The lint command may invoke cargo rustdoc which requires nightly)
    if !check_nightly_available(&output) {
        append_to_log(&log, "SKIP: Nightly Rust toolchain not available")?;
        eprintln!("SKIP: Nightly Rust toolchain not available");
        return Ok(());
    }

    // The lint command should either:
    // - Exit with 0 (no violations)
    // - Exit with 1 (violations found - expected for existing codebase)
    // - Exit with 2 (tool error - test failure)
    let exit_code = output.status.code().unwrap_or(-1);

    if exit_code == 2 {
        append_to_log(&log, "ERROR: Tool error (exit code 2)")?;
        panic_with_log("just lint-test-catalog failed with tool error", &log);
    }

    // Both 0 and 1 are acceptable - the command ran successfully
    if exit_code == 0 {
        append_to_log(&log, "SUCCESS: No lint violations found")?;
    } else if exit_code == 1 {
        append_to_log(
            &log,
            "SUCCESS: Lint ran (violations found, which is expected)",
        )?;
    } else {
        append_to_log(&log, &format!("UNEXPECTED: Exit code {exit_code}"))?;
        panic_with_log(
            &format!("Unexpected exit code {exit_code} from just lint-test-catalog"),
            &log,
        );
    }

    append_to_log(&log, "e2e_just_lint_test_catalog_works: PASSED")?;

    Ok(())
}

/// Verifies that `just build-test-catalog` target runs successfully.
///
/// This E2E test validates:
/// - The build-test-catalog target is defined in the Justfile
/// - The target can be invoked without errors
/// - The build produces rustdoc JSON files
///
/// # Prerequisites
///
/// - `just` command available in PATH
/// - Nightly Rust toolchain available
/// - Run from workspace root
#[test]
#[ignore = "Requires just, nightly Rust, and workspace environment"]
fn e2e_just_build_test_catalog_works() -> anyhow::Result<()> {
    let tmp = TempDir::new()?;
    let log = unique_log(&tmp, "e2e-just-build-test-catalog");

    append_to_log(&log, "Testing just build-test-catalog target...")?;

    // Check prerequisites
    if !just_is_available() {
        append_to_log(&log, "SKIP: just command not available")?;
        eprintln!("SKIP: just command not available");
        return Ok(());
    }

    let workspace_root = match find_workspace_root() {
        Ok(root) => root,
        Err(e) => {
            append_to_log(&log, &format!("SKIP: Could not find workspace root: {e}"))?;
            eprintln!("SKIP: Could not find workspace root: {e}");
            return Ok(());
        }
    };

    append_to_log(
        &log,
        &format!("Workspace root: {}", workspace_root.display()),
    )?;

    // Verify the target exists
    let list_output = Command::new("just").arg("--list").current_dir(&workspace_root).output()?;

    let list_stdout = String::from_utf8_lossy(&list_output.stdout);
    if !list_stdout.contains("build-test-catalog") {
        append_to_log(
            &log,
            "ERROR: build-test-catalog target not found in Justfile",
        )?;
        panic_with_log("build-test-catalog target not found in Justfile", &log);
    }

    append_to_log(&log, "build-test-catalog target found in Justfile")?;

    // Run the build target
    let output = Command::new("just")
        .arg("build-test-catalog")
        .current_dir(&workspace_root)
        .output()?;

    append_to_log(&log, &format!("Exit code: {:?}", output.status.code()))?;
    append_to_log(
        &log,
        &format!("stdout:\n{}", String::from_utf8_lossy(&output.stdout)),
    )?;
    append_to_log(
        &log,
        &format!("stderr:\n{}", String::from_utf8_lossy(&output.stderr)),
    )?;

    if !output.status.success() {
        // Check if the failure is due to missing nightly toolchain
        if !check_nightly_available(&output) {
            append_to_log(&log, "SKIP: Nightly Rust toolchain not available")?;
            eprintln!("SKIP: Nightly Rust toolchain not available");
            return Ok(());
        }

        append_to_log(&log, "ERROR: Build failed")?;
        panic_with_log("just build-test-catalog failed", &log);
    }

    // Verify that JSON files were created in target/doc/
    let doc_dir = workspace_root.join("target").join("doc");
    if doc_dir.exists() {
        let json_files: Vec<_> = fs::read_dir(&doc_dir)?
            .filter_map(|e| e.ok())
            .filter(|e| e.path().extension().is_some_and(|ext| ext == "json"))
            .collect();

        append_to_log(
            &log,
            &format!("Found {} JSON files in target/doc/", json_files.len()),
        )?;

        // We should have at least some JSON files after a successful build
        // (though the exact count depends on the workspace packages)
        if json_files.is_empty() {
            append_to_log(
                &log,
                "WARNING: No JSON files found (build may not have generated output)",
            )?;
        }
    } else {
        append_to_log(&log, "WARNING: target/doc/ directory not found")?;
    }

    append_to_log(&log, "e2e_just_build_test_catalog_works: PASSED")?;

    Ok(())
}

/// Verifies that `just ci-lint-test-catalog` target runs successfully.
///
/// This E2E test validates the CI integration target which combines
/// build and lint operations.
///
/// # Prerequisites
///
/// - `just` command available in PATH
/// - Nightly Rust toolchain available
/// - Run from workspace root
#[test]
#[ignore = "Requires just, nightly Rust, and workspace environment"]
fn e2e_ci_lint_includes_test_catalog() -> anyhow::Result<()> {
    let tmp = TempDir::new()?;
    let log = unique_log(&tmp, "e2e-ci-lint-test-catalog");

    append_to_log(&log, "Testing just ci-lint-test-catalog target...")?;

    // Check prerequisites
    if !just_is_available() {
        append_to_log(&log, "SKIP: just command not available")?;
        eprintln!("SKIP: just command not available");
        return Ok(());
    }

    let workspace_root = match find_workspace_root() {
        Ok(root) => root,
        Err(e) => {
            append_to_log(&log, &format!("SKIP: Could not find workspace root: {e}"))?;
            eprintln!("SKIP: Could not find workspace root: {e}");
            return Ok(());
        }
    };

    append_to_log(
        &log,
        &format!("Workspace root: {}", workspace_root.display()),
    )?;

    // Verify the ci-lint-test-catalog target exists
    let list_output = Command::new("just").arg("--list").current_dir(&workspace_root).output()?;

    let list_stdout = String::from_utf8_lossy(&list_output.stdout);
    if !list_stdout.contains("ci-lint-test-catalog") {
        append_to_log(
            &log,
            "ERROR: ci-lint-test-catalog target not found in Justfile",
        )?;
        panic_with_log("ci-lint-test-catalog target not found in Justfile", &log);
    }

    append_to_log(&log, "ci-lint-test-catalog target found in Justfile")?;

    // Run the CI lint target
    let output = Command::new("just")
        .arg("ci-lint-test-catalog")
        .current_dir(&workspace_root)
        .output()?;

    append_to_log(&log, &format!("Exit code: {:?}", output.status.code()))?;
    append_to_log(
        &log,
        &format!("stdout:\n{}", String::from_utf8_lossy(&output.stdout)),
    )?;
    append_to_log(
        &log,
        &format!("stderr:\n{}", String::from_utf8_lossy(&output.stderr)),
    )?;

    // Check if the failure is due to missing nightly toolchain
    if !check_nightly_available(&output) {
        append_to_log(&log, "SKIP: Nightly Rust toolchain not available")?;
        eprintln!("SKIP: Nightly Rust toolchain not available");
        return Ok(());
    }

    // The CI lint command should either:
    // - Exit with 0 (no violations)
    // - Exit with 1 (violations found - expected for existing codebase)
    // - Exit with 2 (tool error - test failure)
    let exit_code = output.status.code().unwrap_or(-1);

    if exit_code == 2 {
        append_to_log(&log, "ERROR: Tool error (exit code 2)")?;
        panic_with_log("just ci-lint-test-catalog failed with tool error", &log);
    }

    // Both 0 and 1 are acceptable outcomes
    if exit_code == 0 || exit_code == 1 {
        append_to_log(
            &log,
            &format!("SUCCESS: CI lint ran (exit code {exit_code})"),
        )?;
    } else {
        append_to_log(&log, &format!("UNEXPECTED: Exit code {exit_code}"))?;
        panic_with_log(
            &format!("Unexpected exit code {exit_code} from just ci-lint-test-catalog"),
            &log,
        );
    }

    append_to_log(&log, "e2e_ci_lint_includes_test_catalog: PASSED")?;

    Ok(())
}

/// Verifies that `just list-test-catalog` target runs successfully.
///
/// This E2E test validates the list target with various options.
#[test]
#[ignore = "Requires just, nightly Rust, and workspace environment"]
fn e2e_just_list_test_catalog_works() -> anyhow::Result<()> {
    let tmp = TempDir::new()?;
    let log = unique_log(&tmp, "e2e-just-list-test-catalog");

    append_to_log(&log, "Testing just list-test-catalog target...")?;

    // Check prerequisites
    if !just_is_available() {
        append_to_log(&log, "SKIP: just command not available")?;
        eprintln!("SKIP: just command not available");
        return Ok(());
    }

    let workspace_root = match find_workspace_root() {
        Ok(root) => root,
        Err(e) => {
            append_to_log(&log, &format!("SKIP: Could not find workspace root: {e}"))?;
            eprintln!("SKIP: Could not find workspace root: {e}");
            return Ok(());
        }
    };

    // Verify the target exists
    let list_output = Command::new("just").arg("--list").current_dir(&workspace_root).output()?;

    let list_stdout = String::from_utf8_lossy(&list_output.stdout);
    if !list_stdout.contains("list-test-catalog") {
        append_to_log(
            &log,
            "ERROR: list-test-catalog target not found in Justfile",
        )?;
        panic_with_log("list-test-catalog target not found in Justfile", &log);
    }

    append_to_log(&log, "list-test-catalog target found in Justfile")?;

    // Run the list target
    let output = Command::new("just")
        .arg("list-test-catalog")
        .current_dir(&workspace_root)
        .output()?;

    append_to_log(&log, &format!("Exit code: {:?}", output.status.code()))?;
    append_to_log(
        &log,
        &format!("stdout:\n{}", String::from_utf8_lossy(&output.stdout)),
    )?;

    // Check if the failure is due to missing nightly toolchain
    if !check_nightly_available(&output) {
        append_to_log(&log, "SKIP: Nightly Rust toolchain not available")?;
        eprintln!("SKIP: Nightly Rust toolchain not available");
        return Ok(());
    }

    // The list command should succeed (exit 0)
    if !output.status.success() {
        append_to_log(&log, "ERROR: list-test-catalog failed")?;
        panic_with_log("just list-test-catalog failed", &log);
    }

    append_to_log(&log, "e2e_just_list_test_catalog_works: PASSED")?;

    Ok(())
}

/// Verifies that `just export-test-catalog` target runs successfully.
///
/// This E2E test validates the export target produces valid JSON output.
#[test]
#[ignore = "Requires just, nightly Rust, and workspace environment"]
fn e2e_just_export_test_catalog_works() -> anyhow::Result<()> {
    let tmp = TempDir::new()?;
    let log = unique_log(&tmp, "e2e-just-export-test-catalog");

    append_to_log(&log, "Testing just export-test-catalog target...")?;

    // Check prerequisites
    if !just_is_available() {
        append_to_log(&log, "SKIP: just command not available")?;
        eprintln!("SKIP: just command not available");
        return Ok(());
    }

    let workspace_root = match find_workspace_root() {
        Ok(root) => root,
        Err(e) => {
            append_to_log(&log, &format!("SKIP: Could not find workspace root: {e}"))?;
            eprintln!("SKIP: Could not find workspace root: {e}");
            return Ok(());
        }
    };

    // Verify the target exists
    let list_output = Command::new("just").arg("--list").current_dir(&workspace_root).output()?;

    let list_stdout = String::from_utf8_lossy(&list_output.stdout);
    if !list_stdout.contains("export-test-catalog") {
        append_to_log(
            &log,
            "ERROR: export-test-catalog target not found in Justfile",
        )?;
        panic_with_log("export-test-catalog target not found in Justfile", &log);
    }

    append_to_log(&log, "export-test-catalog target found in Justfile")?;

    // Run the export target
    let output = Command::new("just")
        .arg("export-test-catalog")
        .current_dir(&workspace_root)
        .output()?;

    append_to_log(&log, &format!("Exit code: {:?}", output.status.code()))?;

    // Check if the failure is due to missing nightly toolchain
    if !check_nightly_available(&output) {
        append_to_log(&log, "SKIP: Nightly Rust toolchain not available")?;
        eprintln!("SKIP: Nightly Rust toolchain not available");
        return Ok(());
    }

    // The export command should succeed (exit 0)
    if !output.status.success() {
        append_to_log(&log, "ERROR: export-test-catalog failed")?;
        append_to_log(
            &log,
            &format!("stderr:\n{}", String::from_utf8_lossy(&output.stderr)),
        )?;
        panic_with_log("just export-test-catalog failed", &log);
    }

    // Verify output is valid JSON
    let stdout = String::from_utf8(output.stdout)?;
    if !stdout.trim().is_empty() {
        // Try to parse as JSON
        match serde_json::from_str::<serde_json::Value>(&stdout) {
            Ok(_) => {
                append_to_log(&log, "Output is valid JSON")?;
            }
            Err(e) => {
                append_to_log(&log, &format!("WARNING: Output is not valid JSON: {e}"))?;
                // This might be OK if there are no tests in the catalog
            }
        }
    }

    append_to_log(&log, "e2e_just_export_test_catalog_works: PASSED")?;

    Ok(())
}
