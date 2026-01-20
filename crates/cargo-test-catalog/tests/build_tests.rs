// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration tests for the `build` subcommand.
//!
//! These tests verify that the build command correctly invokes cargo rustdoc
//! and generates JSON output for test targets.

use assert_cmd::Command;
use predicates::prelude::*;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Output;
use tempfile::TempDir;

/// Check if a nightly toolchain is available on this system.
///
/// This mirrors the detection logic in the build module:
/// 1. Try `rustc +nightly --version` (rustup style)
/// 2. Check if `rustc --version` reports a nightly version (Nix style)
///
/// Returns true if nightly is available by either method.
fn nightly_is_available() -> bool {
    // Strategy 1: Try rustup-style invocation
    if let Ok(output) = std::process::Command::new("rustc").args(["+nightly", "--version"]).output()
    {
        if output.status.success() {
            let version = String::from_utf8_lossy(&output.stdout);
            if version.contains("nightly") {
                return true;
            }
        }
    }

    // Strategy 2: Check if the default rustc is nightly (Nix-managed)
    if let Ok(output) = std::process::Command::new("rustc").arg("--version").output() {
        if output.status.success() {
            let version = String::from_utf8_lossy(&output.stdout);
            if version.contains("nightly") {
                return true;
            }
        }
    }

    // Strategy 3: Search PATH for any nightly rustc (Nix with both stable and nightly)
    if let Ok(path_var) = std::env::var("PATH") {
        for path_entry in path_var.split(':') {
            let rustc_path = std::path::Path::new(path_entry).join("rustc");
            if rustc_path.exists() {
                if let Ok(output) =
                    std::process::Command::new(&rustc_path).arg("--version").output()
                {
                    if output.status.success() {
                        let version = String::from_utf8_lossy(&output.stdout);
                        if version.contains("nightly") {
                            return true;
                        }
                    }
                }
            }
        }
    }

    false
}

/// Append stdout/stderr to the provided log file for post-mortem debugging.
fn append_output(log: &Path, output: &Output) -> anyhow::Result<()> {
    let mut file = OpenOptions::new().create(true).append(true).open(log)?;
    file.write_all(b"\n--- stdout ---\n")?;
    file.write_all(&output.stdout)?;
    file.write_all(b"\n--- stderr ---\n")?;
    file.write_all(&output.stderr)?;
    Ok(())
}

/// Panic with the log path and size attached for quick navigation.
fn panic_with_logs(prefix: &str, log: &Path, output: &Output) -> ! {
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

/// Create a minimal Rust crate with a test function in a temporary directory.
///
/// The crate structure:
/// ```text
/// <temp_dir>/
///   Cargo.toml
///   src/
///     lib.rs  (contains a #[test] function)
/// ```
fn create_minimal_test_crate(tmp: &TempDir) -> anyhow::Result<PathBuf> {
    let crate_dir = tmp.path().join("test-crate");
    fs::create_dir_all(crate_dir.join("src"))?;

    // Create Cargo.toml
    let cargo_toml = r#"[package]
name = "test-crate"
version = "0.1.0"
edition = "2021"
"#;
    fs::write(crate_dir.join("Cargo.toml"), cargo_toml)?;

    // Create src/lib.rs with a test function
    let lib_rs = r#"//! A minimal test crate for testing cargo-test-catalog.

/// A simple function that adds two numbers.
pub fn add(a: i32, b: i32) -> i32 {
    a + b
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Test that addition works correctly.
    #[test]
    fn test_add_positive_numbers() {
        assert_eq!(add(2, 3), 5);
    }

    /// Test addition with zero.
    #[test]
    fn test_add_with_zero() {
        assert_eq!(add(0, 5), 5);
        assert_eq!(add(5, 0), 5);
    }
}
"#;
    fs::write(crate_dir.join("src").join("lib.rs"), lib_rs)?;

    Ok(crate_dir)
}

/// Test that the build command generates JSON files for a simple crate with tests.
///
/// This test:
/// 1. Creates a minimal test crate in a temp directory
/// 2. Runs `cargo test-catalog build --path <temp_dir>`
/// 3. Verifies that a `.json` file is created in `target/doc/`
///
/// This test is skipped if the nightly toolchain is not available on the system.
#[test]
fn test_build_generates_json_for_simple_crate() -> anyhow::Result<()> {
    if !nightly_is_available() {
        eprintln!("Skipping test: nightly toolchain not available");
        return Ok(());
    }

    let tmp = TempDir::new()?;
    let log = unique_log(&tmp, "build-json-generation");

    // Create a minimal test crate
    let crate_dir = create_minimal_test_crate(&tmp)?;

    // Run cargo test-catalog build
    let mut cmd = Command::new(assert_cmd::cargo::cargo_bin!("cargo-test-catalog"));
    let output = cmd.arg("build").arg("--path").arg(&crate_dir).output()?;

    append_output(&log, &output)?;

    if !output.status.success() {
        panic_with_logs("build command should succeed", &log, &output);
    }

    // Check that JSON file was created in target/doc/
    let doc_dir = crate_dir.join("target").join("doc");

    // Note: The json file will be named after the crate with underscores (test_crate.json)
    let expected_json = doc_dir.join("test_crate.json");

    if !expected_json.exists() {
        // List what's in doc_dir for debugging
        let contents: Vec<_> = if doc_dir.exists() {
            fs::read_dir(&doc_dir)?.filter_map(|e| e.ok()).map(|e| e.path()).collect()
        } else {
            vec![]
        };

        panic!(
            "Expected JSON file not found at {}\nDoc directory contents: {:?}\nSee log: {}",
            expected_json.display(),
            contents,
            log.display()
        );
    }

    // Verify the JSON file is not empty and contains valid JSON
    let json_content = fs::read_to_string(&expected_json)?;
    assert!(!json_content.is_empty(), "JSON file should not be empty");

    // Basic JSON validation - should start with {
    assert!(
        json_content.trim().starts_with('{'),
        "JSON file should start with '{{', got: {}...",
        &json_content[..json_content.len().min(100)]
    );

    Ok(())
}

/// Test that the build command reports the toolchain version being used.
///
/// The output should contain "nightly" if nightly is available, or a version pattern.
#[test]
fn test_build_reports_toolchain_version() -> anyhow::Result<()> {
    if !nightly_is_available() {
        eprintln!("Skipping test: nightly toolchain not available");
        return Ok(());
    }

    let tmp = TempDir::new()?;
    let log = unique_log(&tmp, "toolchain-version");

    // Create a minimal crate (needed for build to proceed past toolchain detection)
    let crate_dir = create_minimal_test_crate(&tmp)?;

    let mut cmd = Command::new(assert_cmd::cargo::cargo_bin!("cargo-test-catalog"));
    let output = cmd.arg("build").arg("--path").arg(&crate_dir).output()?;

    append_output(&log, &output)?;

    // We expect the command to succeed
    if !output.status.success() {
        panic_with_logs("build should succeed with nightly", &log, &output);
    }

    let stdout = String::from_utf8(output.stdout)?;

    // Check that the output mentions "nightly"
    assert!(
        predicate::str::contains("nightly").eval(&stdout),
        "Output should mention 'nightly', got: {stdout}"
    );

    // Check for rustc version pattern (e.g., "rustc 1.XX.0-nightly")
    assert!(
        predicate::str::is_match(r"rustc \d+\.\d+\.\d+-nightly").unwrap().eval(&stdout),
        "Output should contain rustc version pattern 'rustc X.Y.Z-nightly', got: {stdout}"
    );

    Ok(())
}

/// Test that the build command fails gracefully with a clear error for invalid paths.
///
/// Since we can't easily simulate a missing nightly toolchain, we test error handling
/// by providing an invalid workspace path that doesn't contain a Cargo.toml.
#[test]
fn test_build_fails_gracefully_with_invalid_path() -> anyhow::Result<()> {
    if !nightly_is_available() {
        eprintln!("Skipping test: nightly toolchain not available");
        return Ok(());
    }

    let tmp = TempDir::new()?;
    let log = unique_log(&tmp, "invalid-path");

    // Create an empty directory (no Cargo.toml)
    let empty_dir = tmp.path().join("empty-project");
    fs::create_dir_all(&empty_dir)?;

    let mut cmd = Command::new(assert_cmd::cargo::cargo_bin!("cargo-test-catalog"));
    let output = cmd.arg("build").arg("--path").arg(&empty_dir).output()?;

    append_output(&log, &output)?;

    // Command should fail
    assert!(
        !output.status.success(),
        "build should fail for directory without Cargo.toml, status: {}",
        output.status
    );

    let stderr = String::from_utf8(output.stderr)?;

    // Error message should mention Cargo.toml or workspace
    assert!(
        predicate::str::contains("Cargo.toml")
            .or(predicate::str::contains("workspace"))
            .eval(&stderr),
        "Error should mention Cargo.toml or workspace, got: {stderr}"
    );

    Ok(())
}

/// Test that the build command fails gracefully with a nonexistent path.
///
/// Note: This test requires nightly to be available, since path validation happens
/// after toolchain detection.
#[test]
fn test_build_fails_gracefully_with_nonexistent_path() -> anyhow::Result<()> {
    if !nightly_is_available() {
        eprintln!("Skipping test: nightly toolchain not available");
        return Ok(());
    }

    let tmp = TempDir::new()?;
    let log = unique_log(&tmp, "nonexistent-path");

    let nonexistent_path = tmp.path().join("this-path-does-not-exist-12345");

    let mut cmd = Command::new(assert_cmd::cargo::cargo_bin!("cargo-test-catalog"));
    let output = cmd.arg("build").arg("--path").arg(&nonexistent_path).output()?;

    append_output(&log, &output)?;

    // Command should fail
    assert!(
        !output.status.success(),
        "build should fail for nonexistent path, status: {}",
        output.status
    );

    let stderr = String::from_utf8(output.stderr)?;

    // Error message should indicate the path issue
    assert!(
        predicate::str::contains("resolve")
            .or(predicate::str::contains("path"))
            .or(predicate::str::contains("Failed"))
            .eval(&stderr.to_lowercase()),
        "Error should indicate path resolution issue, got: {stderr}"
    );

    Ok(())
}

/// Test that the build command accepts the --force flag.
///
/// This test verifies the flag is recognized and the message is printed.
/// The actual cache invalidation functionality will be implemented later.
#[test]
fn test_build_accepts_force_flag() -> anyhow::Result<()> {
    if !nightly_is_available() {
        eprintln!("Skipping test: nightly toolchain not available");
        return Ok(());
    }

    let tmp = TempDir::new()?;
    let log = unique_log(&tmp, "force-flag");

    // Create a minimal crate
    let crate_dir = create_minimal_test_crate(&tmp)?;

    let mut cmd = Command::new(assert_cmd::cargo::cargo_bin!("cargo-test-catalog"));
    let output = cmd.arg("build").arg("--force").arg("--path").arg(&crate_dir).output()?;

    append_output(&log, &output)?;

    // Command should succeed
    if !output.status.success() {
        panic_with_logs("build --force should succeed", &log, &output);
    }

    let stdout = String::from_utf8(output.stdout)?;

    // The output should mention force/rebuild
    assert!(
        predicate::str::contains("Force")
            .or(predicate::str::contains("force"))
            .eval(&stdout),
        "Output with --force should mention force rebuild, got: {stdout}"
    );

    Ok(())
}

/// Test that the build command uses the -f short flag for --force.
#[test]
fn test_build_accepts_short_force_flag() -> anyhow::Result<()> {
    if !nightly_is_available() {
        eprintln!("Skipping test: nightly toolchain not available");
        return Ok(());
    }

    let tmp = TempDir::new()?;
    let log = unique_log(&tmp, "short-force-flag");

    // Create a minimal crate
    let crate_dir = create_minimal_test_crate(&tmp)?;

    let mut cmd = Command::new(assert_cmd::cargo::cargo_bin!("cargo-test-catalog"));
    let output = cmd.arg("build").arg("-f").arg("--path").arg(&crate_dir).output()?;

    append_output(&log, &output)?;

    // Command should succeed (same as --force)
    if !output.status.success() {
        panic_with_logs("build -f should succeed", &log, &output);
    }

    Ok(())
}

/// Test that the build command uses the -p short flag for --path.
#[test]
fn test_build_accepts_short_path_flag() -> anyhow::Result<()> {
    if !nightly_is_available() {
        eprintln!("Skipping test: nightly toolchain not available");
        return Ok(());
    }

    let tmp = TempDir::new()?;
    let log = unique_log(&tmp, "short-path-flag");

    // Create a minimal crate
    let crate_dir = create_minimal_test_crate(&tmp)?;

    let mut cmd = Command::new(assert_cmd::cargo::cargo_bin!("cargo-test-catalog"));
    let output = cmd.arg("build").arg("-p").arg(&crate_dir).output()?;

    append_output(&log, &output)?;

    // Command should succeed
    if !output.status.success() {
        panic_with_logs("build -p should succeed", &log, &output);
    }

    Ok(())
}

/// Test that the build command provides a clear error message when nightly is not available.
///
/// This test verifies the error message format by checking that the tool produces
/// a meaningful error when nightly is required but not available. Since we can't
/// easily uninstall nightly, we verify the error handling behavior indirectly.
#[test]
fn test_build_error_message_format() -> anyhow::Result<()> {
    // This test verifies error handling is present by checking the module exports
    // the right error types and the CLI handles them gracefully.
    // When nightly IS available, we check that the build succeeds.
    // When nightly is NOT available, we check that a clear error is produced.

    let tmp = TempDir::new()?;
    let log = unique_log(&tmp, "error-format");

    // Create a minimal crate
    let crate_dir = create_minimal_test_crate(&tmp)?;

    let mut cmd = Command::new(assert_cmd::cargo::cargo_bin!("cargo-test-catalog"));
    let output = cmd.arg("build").arg("--path").arg(&crate_dir).output()?;

    append_output(&log, &output)?;

    if nightly_is_available() {
        // If nightly is available, the command should succeed
        if !output.status.success() {
            panic_with_logs(
                "build should succeed when nightly is available",
                &log,
                &output,
            );
        }
    } else {
        // If nightly is not available, the command should fail with a helpful message
        assert!(
            !output.status.success(),
            "build should fail when nightly is not available"
        );

        let stderr = String::from_utf8(output.stderr)?;

        // The error should mention nightly or toolchain
        assert!(
            predicate::str::contains("nightly")
                .or(predicate::str::contains("toolchain"))
                .eval(&stderr.to_lowercase()),
            "Error should mention nightly or toolchain, got: {stderr}"
        );
    }

    Ok(())
}
