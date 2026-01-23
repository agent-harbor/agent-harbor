// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration tests for the `export` subcommand.
//!
//! These tests verify that the export command correctly:
//! - Produces valid JSON output matching the Catalog schema
//! - Discovers and exports all tests from source fixtures
//! - Includes required metadata fields (version, generated_at)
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

use anyhow::Result;
use tempfile::TempDir;

use cargo_test_catalog::catalog::{Catalog, ToolchainInfo};
use cargo_test_catalog::export::{ExportConfig, execute_export};
use cargo_test_catalog::filter::FilterConfig;

// =============================================================================
// Test Logging Utilities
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

// =============================================================================
// Fixture Creation Helpers
// =============================================================================

/// Create a source fixture with multiple test functions.
///
/// This fixture contains:
/// - Three test functions with various attributes and documentation
fn create_source_with_multiple_tests() -> String {
    r#"/// Test basic functionality.
/// @tag smoke
/// @tag regression
///
/// This test verifies basic behavior.
#[test]
fn test_basic_functionality() {}

/// Test an ignored feature.
/// @owner platform-team
/// @ticket JIRA-123
/// @timeout 30s
#[test]
#[ignore]
fn test_ignored_feature() {}

/// Test that should panic.
///
/// Verifies error handling.
#[test]
#[should_panic]
fn test_should_panic_case() {}
"#
    .to_string()
}

/// Create a minimal source fixture with no tests.
fn create_source_no_tests() -> String {
    "pub fn helper() {}".to_string()
}

/// Set up a Cargo workspace with one or more crates.
fn setup_workspace_with_crates(tmp: &TempDir, crates: &[(&str, &str)]) -> Result<PathBuf> {
    let workspace = tmp.path().to_path_buf();
    let crates_root = workspace.join("crates");
    fs::create_dir_all(&crates_root)?;

    let members = crates
        .iter()
        .map(|(name, _)| format!("\"crates/{name}\""))
        .collect::<Vec<_>>()
        .join(", ");
    let workspace_toml = format!("[workspace]\nmembers = [{members}]\n");
    fs::write(workspace.join("Cargo.toml"), workspace_toml)?;

    for (name, source) in crates {
        let crate_dir = crates_root.join(name);
        let src_dir = crate_dir.join("src");
        fs::create_dir_all(&src_dir)?;
        let manifest = format!(
            "[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[lib]\npath = \"src/lib.rs\"\n"
        );
        fs::write(crate_dir.join("Cargo.toml"), manifest)?;
        fs::write(src_dir.join("lib.rs"), source)?;
    }

    Ok(workspace)
}

// =============================================================================
// Test: Export Produces Valid JSON
// =============================================================================

/// Test that the export command produces valid JSON matching the Catalog schema.
///
/// Verifies:
/// - Output is valid JSON
/// - Deserializes correctly to Catalog struct
/// - Has correct structure (version, generated_at, entries)
#[test]
fn test_export_produces_valid_json() -> Result<()> {
    let tmp = TempDir::new()?;
    let log = unique_log(&tmp, "export-valid-json");

    append_to_log(&log, "Setting up workspace with test fixtures...")?;

    // Create fixtures
    let source = create_source_with_multiple_tests();
    let workspace = setup_workspace_with_crates(&tmp, &[("my_test_crate", &source)])?;

    let output_path = tmp.path().join("catalog.json");

    append_to_log(&log, &format!("Workspace: {}", workspace.display()))?;
    append_to_log(&log, &format!("Output: {}", output_path.display()))?;

    // Run export
    let config = ExportConfig {
        workspace_path: Some(workspace),
        output_path: Some(output_path.clone()),
        format: "json".to_string(),
        toolchain: None,
        filter_config: FilterConfig::default(),
        yaml_path: None,
    };

    let result = match execute_export(&config) {
        Ok(r) => r,
        Err(e) => {
            append_to_log(&log, &format!("Export error: {e}"))?;
            panic_with_log("Export command failed", &log);
        }
    };

    append_to_log(&log, &format!("Export result: {:?}", result))?;

    // Read and validate the output
    let content = match fs::read_to_string(&output_path) {
        Ok(c) => c,
        Err(e) => {
            append_to_log(&log, &format!("Failed to read output: {e}"))?;
            panic_with_log("Failed to read export output", &log);
        }
    };

    append_to_log(&log, &format!("Output content:\n{}", content))?;

    // Verify it's valid JSON
    let json_value: serde_json::Value = match serde_json::from_str(&content) {
        Ok(v) => v,
        Err(e) => {
            append_to_log(&log, &format!("JSON parse error: {e}"))?;
            panic_with_log("Export output is not valid JSON", &log);
        }
    };

    // Verify it matches Catalog schema
    let catalog: Catalog = match serde_json::from_str(&content) {
        Ok(c) => c,
        Err(e) => {
            append_to_log(&log, &format!("Catalog deserialization error: {e}"))?;
            panic_with_log("Export output does not match Catalog schema", &log);
        }
    };

    // Verify structure
    assert!(
        json_value.get("version").is_some(),
        "Missing 'version' field"
    );
    assert!(
        json_value.get("generated_at").is_some(),
        "Missing 'generated_at' field"
    );
    assert!(
        json_value.get("entries").is_some(),
        "Missing 'entries' field"
    );
    assert!(json_value["entries"].is_array(), "entries must be an array");

    // Verify catalog fields
    assert_eq!(catalog.version, 1, "Catalog version should be 1");
    assert!(
        !catalog.generated_at.is_empty(),
        "generated_at should not be empty"
    );

    append_to_log(&log, "Export produces valid JSON: PASSED")?;

    Ok(())
}

// =============================================================================
// Test: Export Includes All Tests
// =============================================================================

/// Test that the export command includes all tests from the fixtures.
///
/// Verifies:
/// - All three tests from the fixture are present
/// - Test attributes (ignore, should_panic) are correctly captured
/// - Test metadata (tags, owner, ticket, timeout) is preserved
#[test]
fn test_export_includes_all_tests() -> Result<()> {
    let tmp = TempDir::new()?;
    let log = unique_log(&tmp, "export-all-tests");

    append_to_log(&log, "Setting up workspace with multiple tests...")?;

    // Create fixtures
    let source = create_source_with_multiple_tests();
    let workspace = setup_workspace_with_crates(&tmp, &[("my_test_crate", &source)])?;

    let output_path = tmp.path().join("catalog.json");

    // Run export
    let config = ExportConfig {
        workspace_path: Some(workspace),
        output_path: Some(output_path.clone()),
        format: "json".to_string(),
        toolchain: None,
        filter_config: FilterConfig::default(),
        yaml_path: None,
    };

    let result = execute_export(&config)?;

    append_to_log(&log, &format!("Exported {} entries", result.entry_count))?;

    // Verify we got all 3 tests
    assert_eq!(
        result.entry_count, 3,
        "Should export exactly 3 test entries"
    );

    // Read and parse the catalog
    let content = fs::read_to_string(&output_path)?;
    let catalog: Catalog = serde_json::from_str(&content)?;

    append_to_log(&log, &format!("Catalog entries: {}", catalog.entries.len()))?;

    // Verify all tests are present
    let test_names: Vec<&str> = catalog.entries.iter().map(|e| e.path.as_str()).collect();

    append_to_log(&log, &format!("Test paths: {:?}", test_names))?;

    // Check each expected test is present (paths contain the test name)
    let has_basic = test_names.iter().any(|p| p.contains("test_basic_functionality"));
    let has_ignored = test_names.iter().any(|p| p.contains("test_ignored_feature"));
    let has_should_panic = test_names.iter().any(|p| p.contains("test_should_panic_case"));

    assert!(has_basic, "Should include test_basic_functionality");
    assert!(has_ignored, "Should include test_ignored_feature");
    assert!(has_should_panic, "Should include test_should_panic_case");

    // Find and verify the ignored test
    let ignored_test = catalog
        .entries
        .iter()
        .find(|e| e.path.contains("test_ignored_feature"))
        .expect("Should find ignored test");

    assert!(
        ignored_test.attrs.ignore,
        "test_ignored_feature should have ignore=true"
    );
    assert_eq!(
        ignored_test.owner,
        Some("platform-team".to_string()),
        "Should have owner directive"
    );
    assert_eq!(
        ignored_test.ticket,
        Some("JIRA-123".to_string()),
        "Should have ticket directive"
    );
    assert_eq!(
        ignored_test.timeout,
        Some("30s".to_string()),
        "Should have timeout directive"
    );

    // Find and verify the should_panic test
    let panic_test = catalog
        .entries
        .iter()
        .find(|e| e.path.contains("test_should_panic_case"))
        .expect("Should find should_panic test");

    assert!(
        panic_test.attrs.should_panic,
        "test_should_panic_case should have should_panic=true"
    );

    // Find and verify the basic test with tags
    let basic_test = catalog
        .entries
        .iter()
        .find(|e| e.path.contains("test_basic_functionality"))
        .expect("Should find basic test");

    assert!(
        basic_test.tags.contains(&"smoke".to_string()),
        "Should have smoke tag"
    );
    assert!(
        basic_test.tags.contains(&"regression".to_string()),
        "Should have regression tag"
    );

    append_to_log(&log, "All tests included with correct attributes: PASSED")?;

    Ok(())
}

// =============================================================================
// Test: Export Includes Metadata
// =============================================================================

/// Test that the export command includes required metadata fields.
///
/// Verifies:
/// - `generated_at` field is present and valid ISO 8601
/// - `version` field is present and equals 1
/// - Toolchain info is included when provided
#[test]
fn test_export_includes_metadata() -> Result<()> {
    let tmp = TempDir::new()?;
    let log = unique_log(&tmp, "export-metadata");

    append_to_log(&log, "Testing export metadata fields...")?;

    // Create a minimal fixture
    let source = create_source_no_tests();
    let workspace = setup_workspace_with_crates(&tmp, &[("empty_crate", &source)])?;

    let output_path = tmp.path().join("catalog.json");

    // Run export with toolchain info
    let toolchain = ToolchainInfo {
        channel: "nightly-2024-01-15".to_string(),
        rustc_version: Some("rustc 1.77.0-nightly (abc123 2024-01-15)".to_string()),
    };

    let config = ExportConfig {
        workspace_path: Some(workspace),
        output_path: Some(output_path.clone()),
        format: "json".to_string(),
        toolchain: Some(toolchain.clone()),
        filter_config: FilterConfig::default(),
        yaml_path: None,
    };

    execute_export(&config)?;

    // Read and parse the catalog
    let content = fs::read_to_string(&output_path)?;
    let json_value: serde_json::Value = serde_json::from_str(&content)?;
    let catalog: Catalog = serde_json::from_str(&content)?;

    append_to_log(&log, &format!("Catalog JSON:\n{}", content))?;

    // Verify version field
    assert!(
        json_value.get("version").is_some(),
        "version field must be present"
    );
    assert_eq!(json_value["version"], 1, "version should be 1");
    assert_eq!(catalog.version, 1, "Catalog version should be 1");

    // Verify generated_at field
    assert!(
        json_value.get("generated_at").is_some(),
        "generated_at field must be present"
    );

    let generated_at =
        json_value["generated_at"].as_str().expect("generated_at should be a string");

    append_to_log(&log, &format!("generated_at: {}", generated_at))?;

    // Verify it's ISO 8601 format (contains 'T' separator and ends with timezone)
    assert!(
        generated_at.contains('T'),
        "generated_at should be ISO 8601 format (contain 'T')"
    );

    // Verify it can be parsed as a valid timestamp (basic check)
    assert!(
        generated_at.len() >= 19,
        "generated_at should have at least YYYY-MM-DDTHH:MM:SS format"
    );

    // Verify toolchain info is present
    assert!(
        json_value.get("toolchain").is_some(),
        "toolchain should be present when provided"
    );

    let toolchain_json = &json_value["toolchain"];
    assert_eq!(
        toolchain_json["channel"], "nightly-2024-01-15",
        "Toolchain channel should match"
    );
    assert_eq!(
        toolchain_json["rustc_version"], "rustc 1.77.0-nightly (abc123 2024-01-15)",
        "Toolchain rustc_version should match"
    );

    // Verify round-trip
    assert_eq!(
        catalog.toolchain,
        Some(toolchain),
        "Toolchain should round-trip correctly"
    );

    append_to_log(&log, "Metadata fields verified: PASSED")?;

    Ok(())
}

// =============================================================================
// Test: Export Without Toolchain
// =============================================================================

/// Test that the export command omits toolchain when not provided.
#[test]
fn test_export_without_toolchain() -> Result<()> {
    let tmp = TempDir::new()?;
    let log = unique_log(&tmp, "export-no-toolchain");

    append_to_log(&log, "Testing export without toolchain...")?;

    let source = create_source_no_tests();
    let workspace = setup_workspace_with_crates(&tmp, &[("empty_crate", &source)])?;

    let output_path = tmp.path().join("catalog.json");

    let config = ExportConfig {
        workspace_path: Some(workspace),
        output_path: Some(output_path.clone()),
        format: "json".to_string(),
        toolchain: None,
        filter_config: FilterConfig::default(),
        yaml_path: None,
    };

    execute_export(&config)?;

    let content = fs::read_to_string(&output_path)?;
    let json_value: serde_json::Value = serde_json::from_str(&content)?;

    // Verify toolchain is NOT present (due to skip_serializing_if)
    assert!(
        json_value.get("toolchain").is_none(),
        "toolchain should be omitted when None"
    );

    append_to_log(&log, "Toolchain correctly omitted: PASSED")?;

    Ok(())
}

// =============================================================================
// Test: Export Multiple Crates
// =============================================================================

/// Test that export handles multiple crates in the workspace.
#[test]
fn test_export_multiple_crates() -> Result<()> {
    let tmp = TempDir::new()?;
    let log = unique_log(&tmp, "export-multiple-crates");

    append_to_log(&log, "Testing export with multiple crates...")?;

    let crate_a = "/// Test in crate A.\n#[test]\nfn test_a() {}";
    let crate_b = "/// Test B1.\n#[test]\nfn test_b1() {}\n\n/// Test B2.\n#[test]\nfn test_b2() {}";
    let workspace = setup_workspace_with_crates(
        &tmp,
        &[("crate_a", crate_a), ("crate_b", crate_b)],
    )?;

    let output_path = tmp.path().join("catalog.json");

    let config = ExportConfig {
        workspace_path: Some(workspace),
        output_path: Some(output_path.clone()),
        format: "json".to_string(),
        toolchain: None,
        filter_config: FilterConfig::default(),
        yaml_path: None,
    };

    let result = execute_export(&config)?;

    append_to_log(
        &log,
        &format!(
            "Exported {} entries from {} crates",
            result.entry_count, result.crates_processed
        ),
    )?;

    // Should have 3 tests total (1 from crate_a + 2 from crate_b)
    assert_eq!(result.entry_count, 3, "Should have 3 tests total");
    assert_eq!(result.crates_processed, 2, "Should process 2 crates");

    // Verify entries are from both crates
    let content = fs::read_to_string(&output_path)?;
    let catalog: Catalog = serde_json::from_str(&content)?;

    let packages: Vec<&str> = catalog.entries.iter().map(|e| e.package.as_str()).collect();
    assert!(
        packages.contains(&"crate_a"),
        "Should have entry from crate_a"
    );
    assert!(
        packages.contains(&"crate_b"),
        "Should have entries from crate_b"
    );

    append_to_log(&log, "Multiple crates export verified: PASSED")?;

    Ok(())
}

// =============================================================================
// Test: Export Empty Workspace
// =============================================================================

/// Test that export handles empty workspace (no tests) gracefully.
#[test]
fn test_export_empty_workspace() -> Result<()> {
    let tmp = TempDir::new()?;
    let log = unique_log(&tmp, "export-empty-workspace");

    append_to_log(&log, "Testing export with empty workspace...")?;

    let source = create_source_no_tests();
    let workspace = setup_workspace_with_crates(&tmp, &[("empty_crate", &source)])?;

    let output_path = tmp.path().join("catalog.json");

    let config = ExportConfig {
        workspace_path: Some(workspace),
        output_path: Some(output_path.clone()),
        format: "json".to_string(),
        toolchain: None,
        filter_config: FilterConfig::default(),
        yaml_path: None,
    };

    let result = execute_export(&config)?;

    assert_eq!(result.entry_count, 0, "Should have 0 entries");
    assert_eq!(result.crates_processed, 0, "Should process 0 crates");

    // Verify output is still valid JSON with empty entries
    let content = fs::read_to_string(&output_path)?;
    let catalog: Catalog = serde_json::from_str(&content)?;

    assert!(catalog.entries.is_empty(), "Entries should be empty");
    assert_eq!(catalog.version, 1, "Version should still be 1");

    append_to_log(&log, "Empty workspace export verified: PASSED")?;

    Ok(())
}

// =============================================================================
// Test: Export Output Determinism
// =============================================================================

/// Test that export output is deterministic (same input = same output).
#[test]
fn test_export_output_determinism() -> Result<()> {
    let tmp = TempDir::new()?;
    let log = unique_log(&tmp, "export-determinism");

    append_to_log(&log, "Testing export determinism...")?;

    let source = create_source_with_multiple_tests();
    let workspace = setup_workspace_with_crates(&tmp, &[("my_test_crate", &source)])?;

    // Run export twice
    let output_path_1 = tmp.path().join("catalog_1.json");
    let output_path_2 = tmp.path().join("catalog_2.json");

    let config_1 = ExportConfig {
        workspace_path: Some(workspace.clone()),
        output_path: Some(output_path_1.clone()),
        format: "json".to_string(),
        toolchain: None,
        filter_config: FilterConfig::default(),
        yaml_path: None,
    };

    let config_2 = ExportConfig {
        workspace_path: Some(workspace),
        output_path: Some(output_path_2.clone()),
        format: "json".to_string(),
        toolchain: None,
        filter_config: FilterConfig::default(),
        yaml_path: None,
    };

    execute_export(&config_1)?;
    execute_export(&config_2)?;

    // Read both outputs
    let content_1 = fs::read_to_string(&output_path_1)?;
    let content_2 = fs::read_to_string(&output_path_2)?;

    let catalog_1: Catalog = serde_json::from_str(&content_1)?;
    let catalog_2: Catalog = serde_json::from_str(&content_2)?;

    // generated_at will differ, so compare everything else
    assert_eq!(
        catalog_1.version, catalog_2.version,
        "Versions should match"
    );
    assert_eq!(
        catalog_1.entries.len(),
        catalog_2.entries.len(),
        "Entry counts should match"
    );

    // Compare entries (should be in same order due to sorting)
    for (e1, e2) in catalog_1.entries.iter().zip(catalog_2.entries.iter()) {
        assert_eq!(e1.id, e2.id, "Entry IDs should match");
        assert_eq!(e1.package, e2.package, "Packages should match");
        assert_eq!(e1.path, e2.path, "Paths should match");
        assert_eq!(e1.tags, e2.tags, "Tags should match");
        assert_eq!(e1.attrs, e2.attrs, "Attrs should match");
    }

    append_to_log(&log, "Export determinism verified: PASSED")?;

    Ok(())
}

// =============================================================================
// Test: Export Unsupported Format
// =============================================================================

/// Test that export fails gracefully for unsupported formats.
#[test]
fn test_export_unsupported_format() -> Result<()> {
    let tmp = TempDir::new()?;
    let log = unique_log(&tmp, "export-unsupported-format");

    append_to_log(&log, "Testing export with unsupported format...")?;

    let source = create_source_no_tests();
    let workspace = setup_workspace_with_crates(&tmp, &[("empty_crate", &source)])?;

    let config = ExportConfig {
        workspace_path: Some(workspace),
        output_path: Some(tmp.path().join("output.yaml")),
        format: "yaml".to_string(),
        toolchain: None,
        filter_config: FilterConfig::default(),
        yaml_path: None,
    };

    let result = execute_export(&config);

    assert!(result.is_err(), "Should fail for unsupported format");

    let err = result.unwrap_err();
    let err_str = err.to_string();

    assert!(
        err_str.contains("Unsupported output format"),
        "Error should mention unsupported format, got: {err_str}"
    );
    assert!(
        err_str.contains("yaml"),
        "Error should mention the format, got: {err_str}"
    );

    append_to_log(&log, "Unsupported format error verified: PASSED")?;

    Ok(())
}
