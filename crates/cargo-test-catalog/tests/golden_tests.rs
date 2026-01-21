// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Golden test integration for cargo-test-catalog.
//!
//! This module provides integration tests that compare the actual catalog output
//! from a known test crate against expected "golden" output files. Golden tests
//! help catch unintended changes to the catalog format or parsing behavior.
//!
//! # Golden Test Fixture
//!
//! The golden test crate is located at:
//! `tests/fixtures/golden-test-crate/`
//!
//! It contains test functions demonstrating various documentation styles and
//! lint violations (R001-R004) to verify:
//! - Catalog entry generation with stable IDs
//! - Doc comment parsing and directive extraction
//! - Test attribute detection (ignore, should_panic)
//! - Lint rule triggering
//!
//! # Updating Golden Files
//!
//! When the catalog format intentionally changes, update the golden files:
//!
//! 1. Build the rustdoc JSON from the golden test crate:
//!    ```bash
//!    cd crates/cargo-test-catalog/tests/fixtures/golden-test-crate
//!    cargo +nightly -Z unstable-options rustdoc --tests --output-format json
//!    ```
//!
//! 2. Export the catalog:
//!    ```bash
//!    cd crates/cargo-test-catalog
//!    cargo run -- export --path tests/fixtures/golden-test-crate \
//!        -o tests/fixtures/expected-catalog.json
//!    ```
//!
//! 3. Review the changes carefully to ensure they are intentional.
//!
//! 4. Commit the updated golden file.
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

use anyhow::{Context, Result};
use serde_json::Value;
use tempfile::TempDir;

use cargo_test_catalog::build::{BuildConfig, execute_build};
use cargo_test_catalog::export::{ExportConfig, execute_export};
use cargo_test_catalog::filter::FilterConfig;
use cargo_test_catalog::list::DiscoveryMethod;

// =============================================================================
// Test Utilities
// =============================================================================

/// Append diagnostic output to a log file for post-mortem debugging.
fn append_to_log(log: &Path, message: &str) -> Result<()> {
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

/// Check if a nightly toolchain is available on this system.
///
/// This mirrors the detection logic in the build module:
/// 1. Try `rustc +nightly --version` (rustup style)
/// 2. Check if `rustc --version` reports a nightly version (Nix style)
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

    false
}

/// Get the path to the golden test crate fixture.
fn golden_test_crate_path() -> PathBuf {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    manifest_dir.join("tests").join("fixtures").join("golden-test-crate")
}

/// Get the path to the expected catalog JSON file.
fn expected_catalog_path() -> PathBuf {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    manifest_dir.join("tests").join("fixtures").join("expected-catalog.json")
}

// =============================================================================
// Comparison Utilities
// =============================================================================

/// Compare two catalog entries, ignoring dynamic fields like source location.
///
/// Fields ignored in comparison:
/// - `source` - Line numbers may vary with formatting changes
/// - The comparison is done on all other fields
fn entries_match(actual: &Value, expected: &Value) -> bool {
    // Compare required fields
    if actual.get("id") != expected.get("id") {
        return false;
    }
    if actual.get("package") != expected.get("package") {
        return false;
    }
    if actual.get("target_kind") != expected.get("target_kind") {
        return false;
    }
    if actual.get("target_name") != expected.get("target_name") {
        return false;
    }
    if actual.get("path") != expected.get("path") {
        return false;
    }
    if actual.get("origin") != expected.get("origin") {
        return false;
    }

    // Compare optional fields (normalize None to absence)
    if !optional_field_matches(actual.get("summary"), expected.get("summary")) {
        return false;
    }
    if !optional_field_matches(
        actual.get("details_markdown"),
        expected.get("details_markdown"),
    ) {
        return false;
    }
    if !optional_field_matches(actual.get("owner"), expected.get("owner")) {
        return false;
    }
    if !optional_field_matches(actual.get("ticket"), expected.get("ticket")) {
        return false;
    }
    if !optional_field_matches(actual.get("timeout"), expected.get("timeout")) {
        return false;
    }

    // Compare tags (order matters)
    if !tags_match(actual.get("tags"), expected.get("tags")) {
        return false;
    }

    // Compare attrs (ignore vs should_panic)
    if !attrs_match(actual.get("attrs"), expected.get("attrs")) {
        return false;
    }

    // Note: source field is intentionally NOT compared as line numbers may change

    true
}

/// Check if optional fields match, treating None and absence as equivalent.
fn optional_field_matches(actual: Option<&Value>, expected: Option<&Value>) -> bool {
    match (actual, expected) {
        (None, None) => true,
        (Some(Value::Null), None) | (None, Some(Value::Null)) => true,
        (Some(a), Some(e)) => a == e,
        _ => false,
    }
}

/// Check if tags arrays match.
fn tags_match(actual: Option<&Value>, expected: Option<&Value>) -> bool {
    match (actual, expected) {
        (None, None) => true,
        (Some(Value::Array(a)), None) if a.is_empty() => true,
        (None, Some(Value::Array(e))) if e.is_empty() => true,
        (Some(a), Some(e)) => a == e,
        _ => false,
    }
}

/// Check if attrs objects match.
fn attrs_match(actual: Option<&Value>, expected: Option<&Value>) -> bool {
    let actual_ignore =
        actual.and_then(|a| a.get("ignore")).and_then(|v| v.as_bool()).unwrap_or(false);
    let actual_should_panic = actual
        .and_then(|a| a.get("should_panic"))
        .and_then(|v| v.as_bool())
        .unwrap_or(false);

    let expected_ignore = expected
        .and_then(|e| e.get("ignore"))
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let expected_should_panic = expected
        .and_then(|e| e.get("should_panic"))
        .and_then(|v| v.as_bool())
        .unwrap_or(false);

    actual_ignore == expected_ignore && actual_should_panic == expected_should_panic
}

/// Generate a diff report between actual and expected catalogs.
fn generate_diff_report(actual: &Value, expected: &Value) -> String {
    let mut report = String::new();

    // Compare version
    if actual.get("version") != expected.get("version") {
        report.push_str(&format!(
            "Version mismatch: actual={:?}, expected={:?}\n",
            actual.get("version"),
            expected.get("version")
        ));
    }

    // Get entries
    let actual_entries = actual.get("entries").and_then(|e| e.as_array());
    let expected_entries = expected.get("entries").and_then(|e| e.as_array());

    match (actual_entries, expected_entries) {
        (Some(actual_arr), Some(expected_arr)) => {
            if actual_arr.len() != expected_arr.len() {
                report.push_str(&format!(
                    "Entry count mismatch: actual={}, expected={}\n",
                    actual_arr.len(),
                    expected_arr.len()
                ));
            }

            // Build maps by ID for easier comparison
            let actual_by_id: std::collections::HashMap<_, _> = actual_arr
                .iter()
                .filter_map(|e| e.get("id").and_then(|id| id.as_str()).map(|id| (id, e)))
                .collect();

            let expected_by_id: std::collections::HashMap<_, _> = expected_arr
                .iter()
                .filter_map(|e| e.get("id").and_then(|id| id.as_str()).map(|id| (id, e)))
                .collect();

            // Check for missing entries
            for id in expected_by_id.keys() {
                if !actual_by_id.contains_key(id) {
                    report.push_str(&format!("Missing entry: {}\n", id));
                }
            }

            // Check for extra entries
            for id in actual_by_id.keys() {
                if !expected_by_id.contains_key(id) {
                    report.push_str(&format!("Extra entry: {}\n", id));
                }
            }

            // Compare matching entries
            for (id, expected_entry) in &expected_by_id {
                if let Some(actual_entry) = actual_by_id.get(id) {
                    if !entries_match(actual_entry, expected_entry) {
                        report.push_str(&format!("\nEntry mismatch for '{}':\n", id));
                        report.push_str(&format!(
                            "  Actual:   {}\n",
                            serde_json::to_string(actual_entry).unwrap_or_default()
                        ));
                        report.push_str(&format!(
                            "  Expected: {}\n",
                            serde_json::to_string(expected_entry).unwrap_or_default()
                        ));
                    }
                }
            }
        }
        _ => {
            report.push_str("Entries field mismatch or missing\n");
        }
    }

    if report.is_empty() {
        "No differences found".to_string()
    } else {
        report
    }
}

// =============================================================================
// Test: Golden Catalog Matches Expected
// =============================================================================

/// Test that the catalog generated from the golden test crate matches the expected output.
///
/// This test:
/// 1. Builds rustdoc JSON from the golden test crate
/// 2. Exports the catalog using the standard export functionality
/// 3. Compares the result against the expected catalog JSON
///
/// The comparison ignores:
/// - `generated_at` timestamp (varies with each run)
/// - `source` location (line numbers may change with formatting)
///
/// This test requires the nightly toolchain and is skipped if unavailable.
#[test]
fn test_golden_catalog_matches_expected() -> Result<()> {
    if !nightly_is_available() {
        eprintln!("Skipping golden test: nightly toolchain not available");
        return Ok(());
    }

    let tmp = TempDir::new()?;
    let log = unique_log(&tmp, "golden-catalog");

    append_to_log(&log, "Starting golden catalog test...")?;

    // Step 1: Get paths
    let golden_crate_path = golden_test_crate_path();
    let expected_path = expected_catalog_path();

    append_to_log(
        &log,
        &format!("Golden crate path: {}", golden_crate_path.display()),
    )?;
    append_to_log(
        &log,
        &format!("Expected catalog path: {}", expected_path.display()),
    )?;

    // Verify the golden crate exists
    if !golden_crate_path.join("Cargo.toml").exists() {
        append_to_log(&log, "ERROR: Golden test crate not found")?;
        panic_with_log(
            &format!(
                "Golden test crate not found at {}",
                golden_crate_path.display()
            ),
            &log,
        );
    }

    // Step 2: Build rustdoc JSON from the golden test crate
    append_to_log(&log, "Building rustdoc JSON...")?;

    let build_config = BuildConfig::new(Some(golden_crate_path.clone()), false);

    let build_result = match execute_build(&build_config) {
        Ok(result) => result,
        Err(e) => {
            append_to_log(&log, &format!("Build error: {}", e))?;
            panic_with_log("Failed to build rustdoc JSON from golden test crate", &log);
        }
    };

    append_to_log(
        &log,
        &format!(
            "Build complete. Generated {} JSON files",
            build_result.json_files.len()
        ),
    )?;

    if build_result.json_files.is_empty() {
        append_to_log(&log, "ERROR: No JSON files generated")?;
        panic_with_log("Build produced no JSON files", &log);
    }

    // Step 3: Export the catalog
    append_to_log(&log, "Exporting catalog...")?;

    let output_path = tmp.path().join("actual-catalog.json");

    let export_config = ExportConfig {
        workspace_path: Some(golden_crate_path),
        output_path: Some(output_path.clone()),
        format: "json".to_string(),
        toolchain: None,
        filter_config: FilterConfig::default(),
        yaml_path: None,
        discovery: DiscoveryMethod::Rustdoc,
    };

    let export_result = match execute_export(&export_config) {
        Ok(result) => result,
        Err(e) => {
            append_to_log(&log, &format!("Export error: {}", e))?;
            panic_with_log("Failed to export catalog", &log);
        }
    };

    append_to_log(
        &log,
        &format!("Exported {} entries", export_result.entry_count),
    )?;

    // Step 4: Read and parse both catalogs
    let actual_content = fs::read_to_string(&output_path)
        .with_context(|| format!("Failed to read actual catalog: {}", output_path.display()))?;

    let expected_content = fs::read_to_string(&expected_path).with_context(|| {
        format!(
            "Failed to read expected catalog: {}",
            expected_path.display()
        )
    })?;

    append_to_log(&log, &format!("Actual catalog:\n{}", actual_content))?;
    append_to_log(&log, &format!("Expected catalog:\n{}", expected_content))?;

    let actual_json: Value = serde_json::from_str(&actual_content)
        .with_context(|| "Failed to parse actual catalog JSON")?;

    let expected_json: Value = serde_json::from_str(&expected_content)
        .with_context(|| "Failed to parse expected catalog JSON")?;

    // Step 5: Compare catalogs (ignoring dynamic fields)
    append_to_log(&log, "Comparing catalogs...")?;

    // Verify version matches
    let actual_version = actual_json.get("version");
    let expected_version = expected_json.get("version");

    if actual_version != expected_version {
        append_to_log(
            &log,
            &format!(
                "Version mismatch: actual={:?}, expected={:?}",
                actual_version, expected_version
            ),
        )?;
        panic_with_log("Catalog version mismatch", &log);
    }

    // Get entries
    let actual_entries = actual_json
        .get("entries")
        .and_then(|e| e.as_array())
        .ok_or_else(|| anyhow::anyhow!("Actual catalog has no entries array"))?;

    let expected_entries = expected_json
        .get("entries")
        .and_then(|e| e.as_array())
        .ok_or_else(|| anyhow::anyhow!("Expected catalog has no entries array"))?;

    // Check entry count
    if actual_entries.len() != expected_entries.len() {
        append_to_log(
            &log,
            &format!(
                "Entry count mismatch: actual={}, expected={}",
                actual_entries.len(),
                expected_entries.len()
            ),
        )?;

        let diff = generate_diff_report(&actual_json, &expected_json);
        append_to_log(&log, &format!("Diff report:\n{}", diff))?;

        panic_with_log(
            &format!(
                "Entry count mismatch: actual={}, expected={}",
                actual_entries.len(),
                expected_entries.len()
            ),
            &log,
        );
    }

    // Compare each entry (entries should be sorted by ID)
    let mut mismatches = Vec::new();

    for (actual_entry, expected_entry) in actual_entries.iter().zip(expected_entries.iter()) {
        if !entries_match(actual_entry, expected_entry) {
            let actual_id = actual_entry.get("id").and_then(|v| v.as_str()).unwrap_or("<no id>");
            let expected_id =
                expected_entry.get("id").and_then(|v| v.as_str()).unwrap_or("<no id>");

            mismatches.push(format!(
                "Entry mismatch:\n  Actual ID: {}\n  Expected ID: {}\n  Actual: {}\n  Expected: {}",
                actual_id,
                expected_id,
                serde_json::to_string_pretty(actual_entry).unwrap_or_default(),
                serde_json::to_string_pretty(expected_entry).unwrap_or_default()
            ));
        }
    }

    if !mismatches.is_empty() {
        for mismatch in &mismatches {
            append_to_log(&log, mismatch)?;
        }
        panic_with_log(
            &format!("Found {} entry mismatches", mismatches.len()),
            &log,
        );
    }

    append_to_log(&log, "Golden catalog test PASSED")?;

    Ok(())
}

/// Test that the golden test crate compiles without errors.
///
/// This is a basic sanity check to ensure the fixture crate is valid Rust code.
#[test]
fn test_golden_crate_compiles() -> Result<()> {
    let golden_crate_path = golden_test_crate_path();

    // Verify the golden crate exists
    assert!(
        golden_crate_path.join("Cargo.toml").exists(),
        "Golden test crate Cargo.toml not found at {}",
        golden_crate_path.display()
    );

    assert!(
        golden_crate_path.join("src").join("lib.rs").exists(),
        "Golden test crate lib.rs not found"
    );

    // Try to compile with cargo check (doesn't require nightly)
    let output = std::process::Command::new("cargo")
        .arg("check")
        .current_dir(&golden_crate_path)
        .output()?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        panic!("Golden test crate failed to compile:\n{}", stderr);
    }

    Ok(())
}

/// Test that the expected catalog JSON file is valid.
///
/// This verifies the golden file can be parsed as a valid Catalog structure.
#[test]
fn test_expected_catalog_is_valid_json() -> Result<()> {
    let expected_path = expected_catalog_path();

    // Verify the file exists
    assert!(
        expected_path.exists(),
        "Expected catalog file not found at {}",
        expected_path.display()
    );

    // Read and parse as JSON
    let content = fs::read_to_string(&expected_path)?;
    let json: Value =
        serde_json::from_str(&content).with_context(|| "Expected catalog is not valid JSON")?;

    // Verify required fields
    assert!(
        json.get("version").is_some(),
        "Expected catalog missing 'version' field"
    );
    assert!(
        json.get("entries").is_some(),
        "Expected catalog missing 'entries' field"
    );

    // Verify entries is an array
    assert!(
        json.get("entries").unwrap().is_array(),
        "Expected catalog 'entries' should be an array"
    );

    // Verify it can be deserialized to Catalog (except for the placeholder generated_at)
    // We don't fully deserialize because generated_at is "IGNORED_IN_COMPARISON"
    let entries = json.get("entries").unwrap().as_array().unwrap();
    assert!(
        !entries.is_empty(),
        "Expected catalog should have at least one entry"
    );

    // Check that entries have required fields
    for (i, entry) in entries.iter().enumerate() {
        assert!(entry.get("id").is_some(), "Entry {} missing 'id' field", i);
        assert!(
            entry.get("package").is_some(),
            "Entry {} missing 'package' field",
            i
        );
        assert!(
            entry.get("target_kind").is_some(),
            "Entry {} missing 'target_kind' field",
            i
        );
        assert!(
            entry.get("target_name").is_some(),
            "Entry {} missing 'target_name' field",
            i
        );
        assert!(
            entry.get("path").is_some(),
            "Entry {} missing 'path' field",
            i
        );
        assert!(
            entry.get("origin").is_some(),
            "Entry {} missing 'origin' field",
            i
        );
    }

    Ok(())
}

/// Test that the expected catalog has the expected number of entries.
///
/// The golden test crate has 9 test functions.
#[test]
fn test_expected_catalog_entry_count() -> Result<()> {
    let expected_path = expected_catalog_path();
    let content = fs::read_to_string(&expected_path)?;
    let json: Value = serde_json::from_str(&content)?;

    let entries = json.get("entries").and_then(|e| e.as_array()).unwrap();

    // The golden test crate has 9 test functions:
    // 1. test_01_full_documentation
    // 2. test_02_minimal_documentation
    // 3. test_03_multiple_tags
    // 4. test_04_no_documentation (R001 violation)
    // 5. test_05_no_summary (R002 violation)
    // 6. test_06_invalid_tag (R003 violation)
    // 7. test_07_duplicate_tags (R004 violation)
    // 8. test_08_ignored
    // 9. test_09_should_panic
    assert_eq!(
        entries.len(),
        9,
        "Expected catalog should have exactly 9 entries for the 9 test functions"
    );

    Ok(())
}
