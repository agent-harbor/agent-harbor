// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration tests for the catalog data model.
//!
//! These tests verify:
//! - Catalog entry serialization to JSON and deserialization back
//! - Stable and deterministic ID generation
//! - Schema version field presence in serialized output
//! - Conversion from TestFunction to CatalogEntry
//! - Integration with rustdoc JSON parsing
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

use cargo_test_catalog::catalog::{
    Catalog, CatalogEntry, Origin, Source, TestAttrs, ToolchainInfo, generate_id,
};
use cargo_test_catalog::parse::parse_rustdoc_json;
use cargo_test_catalog::test_discovery::find_all_tests;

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

/// Create a CatalogEntry with all fields populated for testing.
fn create_fully_populated_entry() -> CatalogEntry {
    CatalogEntry {
        id: "my_crate/test:integration_tests::auth::test_login_success".to_string(),
        id_hash: None,
        package: "my_crate".to_string(),
        target_kind: "test".to_string(),
        target_name: "integration_tests".to_string(),
        path: "auth::test_login_success".to_string(),
        summary: Some("Test that user login works correctly.".to_string()),
        details_markdown: Some(
            "Test that user login works correctly.\n\nVerifies the authentication flow."
                .to_string(),
        ),
        tags: vec![
            "auth".to_string(),
            "smoke".to_string(),
            "regression".to_string(),
        ],
        owner: Some("security-team".to_string()),
        ticket: Some("JIRA-1234".to_string()),
        timeout: Some("30s".to_string()),
        attrs: TestAttrs {
            ignore: true,
            should_panic: false,
        },
        source: Some(Source {
            file: PathBuf::from("tests/integration_tests/auth.rs"),
            line: 42,
        }),
        origin: Origin::Rustdoc,
        origin_ref: None,
    }
}

/// Create a minimal CatalogEntry with only required fields.
fn create_minimal_entry() -> CatalogEntry {
    CatalogEntry {
        id: "pkg/lib:pkg::test_basic".to_string(),
        id_hash: None,
        package: "pkg".to_string(),
        target_kind: "lib".to_string(),
        target_name: "pkg".to_string(),
        path: "test_basic".to_string(),
        summary: None,
        details_markdown: None,
        tags: vec![],
        owner: None,
        ticket: None,
        timeout: None,
        attrs: TestAttrs::default(),
        source: None,
        origin: Origin::Rustdoc,
        origin_ref: None,
    }
}

/// Create a rustdoc JSON fixture with a test function.
fn create_rustdoc_json_with_test() -> String {
    serde_json::json!({
        "root": 0,
        "crate_version": "0.1.0",
        "includes_private": true,
        "index": {
            "0": {
                "id": 0,
                "crate_id": 0,
                "name": "test_crate",
                "span": null,
                "visibility": "public",
                "docs": null,
                "links": {},
                "attrs": [],
                "deprecation": null,
                "inner": {
                    "module": {
                        "is_crate": true,
                        "items": [1],
                        "is_stripped": false
                    }
                }
            },
            "1": {
                "id": 1,
                "crate_id": 0,
                "name": "test_catalog_integration",
                "span": {
                    "filename": "src/lib.rs",
                    "begin": [10, 1],
                    "end": [15, 2]
                },
                "visibility": "default",
                "docs": "Test the catalog integration.\n@tag integration\n@owner platform-team\n@timeout 5s\n\nThis test verifies catalog functionality.",
                "links": {},
                "attrs": [{"other": "#[test]"}, {"other": "#[ignore]"}],
                "deprecation": null,
                "inner": {
                    "function": {
                        "sig": {
                            "inputs": [],
                            "output": null,
                            "is_c_variadic": false
                        },
                        "generics": {
                            "params": [],
                            "where_predicates": []
                        },
                        "header": {
                            "is_const": false,
                            "is_unsafe": false,
                            "is_async": false,
                            "abi": "Rust"
                        },
                        "has_body": true
                    }
                }
            }
        },
        "paths": {
            "0": { "crate_id": 0, "path": ["test_crate"], "kind": "module" },
            "1": { "crate_id": 0, "path": ["test_crate", "test_catalog_integration"], "kind": "function" }
        },
        "external_crates": {},
        "target": { "triple": "x86_64-unknown-linux-gnu", "target_features": [] },
        "format_version": 36
    })
    .to_string()
}

// =============================================================================
// Test: Catalog Entry Serialization
// =============================================================================

/// Test that a CatalogEntry with all fields populated serializes correctly
/// and deserializes back to an equal value.
///
/// Verifies:
/// - All fields are present in the JSON output
/// - Round-trip serialization preserves all data
/// - JSON structure matches expected schema
#[test]
fn test_catalog_entry_serialization() -> Result<()> {
    let tmp = TempDir::new()?;
    let log = unique_log(&tmp, "catalog-entry-serialization");

    append_to_log(&log, "Testing CatalogEntry serialization...")?;

    let entry = create_fully_populated_entry();
    append_to_log(&log, &format!("Created entry: {:?}", entry))?;

    // Serialize to JSON
    let json = match serde_json::to_string_pretty(&entry) {
        Ok(j) => j,
        Err(e) => {
            append_to_log(&log, &format!("Serialization error: {e}"))?;
            panic_with_log("Failed to serialize CatalogEntry", &log);
        }
    };

    append_to_log(&log, &format!("Serialized JSON:\n{}", json))?;

    // Verify JSON structure
    let json_value: serde_json::Value = serde_json::from_str(&json)?;

    // Check required fields are present
    assert!(json_value.get("id").is_some(), "Missing 'id' field");
    assert!(
        json_value.get("package").is_some(),
        "Missing 'package' field"
    );
    assert!(
        json_value.get("target_kind").is_some(),
        "Missing 'target_kind' field"
    );
    assert!(
        json_value.get("target_name").is_some(),
        "Missing 'target_name' field"
    );
    assert!(json_value.get("path").is_some(), "Missing 'path' field");
    assert!(json_value.get("origin").is_some(), "Missing 'origin' field");
    assert!(json_value.get("attrs").is_some(), "Missing 'attrs' field");

    // Check optional fields are present when populated
    assert!(
        json_value.get("summary").is_some(),
        "Missing 'summary' field"
    );
    assert!(
        json_value.get("details_markdown").is_some(),
        "Missing 'details_markdown' field"
    );
    assert!(json_value.get("tags").is_some(), "Missing 'tags' field");
    assert!(json_value.get("owner").is_some(), "Missing 'owner' field");
    assert!(json_value.get("ticket").is_some(), "Missing 'ticket' field");
    assert!(
        json_value.get("timeout").is_some(),
        "Missing 'timeout' field"
    );
    assert!(json_value.get("source").is_some(), "Missing 'source' field");

    // Verify field values
    assert_eq!(
        json_value["id"],
        "my_crate/test:integration_tests::auth::test_login_success"
    );
    assert_eq!(json_value["package"], "my_crate");
    assert_eq!(json_value["target_kind"], "test");
    assert_eq!(json_value["target_name"], "integration_tests");
    assert_eq!(json_value["path"], "auth::test_login_success");
    assert_eq!(json_value["origin"], "rustdoc");

    // Verify tags array
    let tags = json_value["tags"].as_array().expect("tags should be array");
    assert_eq!(tags.len(), 3);
    assert_eq!(tags[0], "auth");
    assert_eq!(tags[1], "smoke");
    assert_eq!(tags[2], "regression");

    // Verify source object
    let source = &json_value["source"];
    assert_eq!(source["file"], "tests/integration_tests/auth.rs");
    assert_eq!(source["line"], 42);

    // Verify attrs
    let attrs = &json_value["attrs"];
    assert_eq!(attrs["ignore"], true);
    // should_panic is false, so it should be skipped due to skip_serializing_if
    // But since ignore is true, attrs is present

    append_to_log(&log, "JSON structure verified successfully")?;

    // Deserialize back and verify equality
    let deserialized: CatalogEntry = serde_json::from_str(&json)?;
    assert_eq!(entry, deserialized, "Round-trip should preserve all data");

    append_to_log(&log, "Round-trip serialization verified successfully")?;

    Ok(())
}

/// Test that optional fields are correctly omitted when None/empty.
#[test]
fn test_catalog_entry_optional_fields_omitted() -> Result<()> {
    let tmp = TempDir::new()?;
    let log = unique_log(&tmp, "optional-fields-omitted");

    append_to_log(&log, "Testing optional fields are omitted when empty...")?;

    let entry = create_minimal_entry();

    let json = serde_json::to_string_pretty(&entry)?;
    append_to_log(&log, &format!("Serialized JSON:\n{}", json))?;

    let json_value: serde_json::Value = serde_json::from_str(&json)?;

    // These optional fields should not be present when None/empty
    assert!(
        json_value.get("summary").is_none(),
        "summary should be omitted when None"
    );
    assert!(
        json_value.get("details_markdown").is_none(),
        "details_markdown should be omitted when None"
    );
    assert!(
        json_value.get("tags").is_none(),
        "tags should be omitted when empty"
    );
    assert!(
        json_value.get("owner").is_none(),
        "owner should be omitted when None"
    );
    assert!(
        json_value.get("ticket").is_none(),
        "ticket should be omitted when None"
    );
    assert!(
        json_value.get("timeout").is_none(),
        "timeout should be omitted when None"
    );
    assert!(
        json_value.get("source").is_none(),
        "source should be omitted when None"
    );

    // attrs should still be present but with no inner fields (since both are false)
    let attrs = &json_value["attrs"];
    assert!(
        attrs.get("ignore").is_none(),
        "ignore should be omitted when false"
    );
    assert!(
        attrs.get("should_panic").is_none(),
        "should_panic should be omitted when false"
    );

    append_to_log(&log, "Optional fields correctly omitted")?;

    // Verify round-trip still works
    let deserialized: CatalogEntry = serde_json::from_str(&json)?;
    assert_eq!(entry, deserialized);

    Ok(())
}

// =============================================================================
// Test: Stable ID Generation
// =============================================================================

/// Test that ID generation is deterministic - the same inputs always
/// produce the same output.
///
/// Verifies:
/// - Multiple calls with same arguments produce identical IDs
/// - IDs are stable across multiple invocations
#[test]
fn test_stable_id_generation() -> Result<()> {
    let tmp = TempDir::new()?;
    let log = unique_log(&tmp, "stable-id-generation");

    append_to_log(&log, "Testing stable ID generation...")?;

    // Test case 1: Library test
    let id1a = generate_id("my_crate", "lib", "my_crate", "tests::test_foo");
    let id1b = generate_id("my_crate", "lib", "my_crate", "tests::test_foo");
    let id1c = generate_id("my_crate", "lib", "my_crate", "tests::test_foo");

    assert_eq!(id1a, id1b, "IDs should be identical across calls");
    assert_eq!(id1b, id1c, "IDs should be identical across calls");
    append_to_log(&log, &format!("Library ID: {}", id1a))?;

    // Test case 2: Integration test
    let id2a = generate_id(
        "auth_service",
        "test",
        "integration_tests",
        "auth::test_login_success",
    );
    let id2b = generate_id(
        "auth_service",
        "test",
        "integration_tests",
        "auth::test_login_success",
    );

    assert_eq!(id2a, id2b, "Integration test IDs should be identical");
    append_to_log(&log, &format!("Integration test ID: {}", id2a))?;

    // Test case 3: Binary test
    let id3a = generate_id("my_app", "bin", "my_app", "cli::test_help_command");
    let id3b = generate_id("my_app", "bin", "my_app", "cli::test_help_command");

    assert_eq!(id3a, id3b, "Binary test IDs should be identical");
    append_to_log(&log, &format!("Binary ID: {}", id3a))?;

    // Test case 4: Verify format is correct
    assert_eq!(
        id1a, "my_crate/lib:my_crate::tests::test_foo",
        "ID format should be {{package}}/{{target_kind}}:{{target_name}}::{{path}}"
    );
    assert_eq!(
        id2a, "auth_service/test:integration_tests::auth::test_login_success",
        "ID format should be {{package}}/{{target_kind}}:{{target_name}}::{{path}}"
    );
    assert_eq!(
        id3a, "my_app/bin:my_app::cli::test_help_command",
        "ID format should be {{package}}/{{target_kind}}:{{target_name}}::{{path}}"
    );

    append_to_log(&log, "All ID generation tests passed")?;

    Ok(())
}

/// Test that different test locations produce different IDs.
#[test]
fn test_id_uniqueness() -> Result<()> {
    let tmp = TempDir::new()?;
    let log = unique_log(&tmp, "id-uniqueness");

    append_to_log(&log, "Testing ID uniqueness...")?;

    // Same test name, different packages
    let id1 = generate_id("crate_a", "lib", "crate_a", "test_foo");
    let id2 = generate_id("crate_b", "lib", "crate_b", "test_foo");
    assert_ne!(id1, id2, "Different packages should produce different IDs");
    append_to_log(&log, &format!("Different packages: {} vs {}", id1, id2))?;

    // Same package, different target kinds
    let id3 = generate_id("my_crate", "lib", "my_crate", "test_foo");
    let id4 = generate_id("my_crate", "test", "tests", "test_foo");
    assert_ne!(
        id3, id4,
        "Different target kinds should produce different IDs"
    );
    append_to_log(&log, &format!("Different targets: {} vs {}", id3, id4))?;

    // Same package and target, different paths
    let id5 = generate_id("my_crate", "lib", "my_crate", "mod_a::test_foo");
    let id6 = generate_id("my_crate", "lib", "my_crate", "mod_b::test_foo");
    assert_ne!(id5, id6, "Different paths should produce different IDs");
    append_to_log(&log, &format!("Different paths: {} vs {}", id5, id6))?;

    append_to_log(&log, "ID uniqueness verified")?;

    Ok(())
}

/// Test ID generation with various package/target/path combinations.
#[test]
fn test_id_generation_various_combinations() -> Result<()> {
    let tmp = TempDir::new()?;
    let log = unique_log(&tmp, "id-combinations");

    append_to_log(&log, "Testing ID generation with various combinations...")?;

    let test_cases = vec![
        // (package, target_kind, target_name, path, expected_id)
        ("simple", "lib", "simple", "test", "simple/lib:simple::test"),
        (
            "my-crate",
            "lib",
            "my_crate",
            "test",
            "my-crate/lib:my_crate::test",
        ),
        (
            "pkg",
            "test",
            "integration",
            "mod::test",
            "pkg/test:integration::mod::test",
        ),
        (
            "app",
            "bin",
            "cli",
            "commands::test_run",
            "app/bin:cli::commands::test_run",
        ),
        (
            "bench_crate",
            "bench",
            "benchmarks",
            "perf::bench_sort",
            "bench_crate/bench:benchmarks::perf::bench_sort",
        ),
        (
            "example_crate",
            "example",
            "demo",
            "test_demo",
            "example_crate/example:demo::test_demo",
        ),
    ];

    for (package, target_kind, target_name, path, expected) in test_cases {
        let id = generate_id(package, target_kind, target_name, path);
        assert_eq!(
            id, expected,
            "ID for {}/{}/{}::{} should match expected",
            package, target_kind, target_name, path
        );
        append_to_log(&log, &format!("OK: {} == {}", id, expected))?;
    }

    append_to_log(&log, "All combinations verified")?;

    Ok(())
}

// =============================================================================
// Test: Catalog Version Field
// =============================================================================

/// Test that the catalog has the correct version field when serialized.
///
/// Verifies:
/// - `"version": 1` is present in the serialized JSON
/// - Version is at the expected schema version
#[test]
fn test_catalog_version_field() -> Result<()> {
    let tmp = TempDir::new()?;
    let log = unique_log(&tmp, "catalog-version");

    append_to_log(&log, "Testing catalog version field...")?;

    let catalog = Catalog::new();

    // Verify version in the struct
    assert_eq!(
        catalog.version,
        Catalog::current_version(),
        "Catalog version should match current_version()"
    );
    assert_eq!(catalog.version, 1, "Current version should be 1");

    // Serialize to JSON
    let json = serde_json::to_string_pretty(&catalog)?;
    append_to_log(&log, &format!("Serialized JSON:\n{}", json))?;

    // Parse JSON and verify version field
    let json_value: serde_json::Value = serde_json::from_str(&json)?;

    assert!(
        json_value.get("version").is_some(),
        "version field must be present"
    );
    assert_eq!(json_value["version"], 1, "version field should be 1");

    // Verify the constant
    assert_eq!(
        cargo_test_catalog::catalog::CATALOG_SCHEMA_VERSION,
        1,
        "CATALOG_SCHEMA_VERSION constant should be 1"
    );

    append_to_log(&log, "Version field verified")?;

    Ok(())
}

/// Test that catalog serialization includes all required fields.
#[test]
fn test_catalog_required_fields() -> Result<()> {
    let tmp = TempDir::new()?;
    let log = unique_log(&tmp, "catalog-required-fields");

    append_to_log(&log, "Testing catalog required fields...")?;

    let catalog = Catalog::new();
    let json = serde_json::to_string_pretty(&catalog)?;
    let json_value: serde_json::Value = serde_json::from_str(&json)?;

    // Required fields that must always be present
    assert!(json_value.get("version").is_some(), "version is required");
    assert!(
        json_value.get("generated_at").is_some(),
        "generated_at is required"
    );
    assert!(json_value.get("entries").is_some(), "entries is required");

    // Verify entries is an array
    assert!(json_value["entries"].is_array(), "entries must be an array");

    // Verify generated_at is a non-empty string (ISO 8601 format)
    let generated_at =
        json_value["generated_at"].as_str().expect("generated_at should be a string");
    assert!(!generated_at.is_empty(), "generated_at should not be empty");
    // Basic ISO 8601 check - contains T separator
    assert!(
        generated_at.contains('T'),
        "generated_at should be ISO 8601 format"
    );

    append_to_log(&log, &format!("generated_at: {}", generated_at))?;
    append_to_log(&log, "All required fields present")?;

    Ok(())
}

/// Test catalog with toolchain information.
#[test]
fn test_catalog_with_toolchain() -> Result<()> {
    let tmp = TempDir::new()?;
    let log = unique_log(&tmp, "catalog-toolchain");

    append_to_log(&log, "Testing catalog with toolchain info...")?;

    let toolchain = ToolchainInfo {
        channel: "nightly-2024-01-15".to_string(),
        rustc_version: Some("rustc 1.77.0-nightly (abc123 2024-01-15)".to_string()),
    };

    let catalog = Catalog::new_with_entries(vec![], Some(toolchain.clone()));

    let json = serde_json::to_string_pretty(&catalog)?;
    append_to_log(&log, &format!("Serialized JSON:\n{}", json))?;

    let json_value: serde_json::Value = serde_json::from_str(&json)?;

    // Verify toolchain is present
    assert!(
        json_value.get("toolchain").is_some(),
        "toolchain should be present"
    );

    let toolchain_json = &json_value["toolchain"];
    assert_eq!(toolchain_json["channel"], "nightly-2024-01-15");
    assert_eq!(
        toolchain_json["rustc_version"],
        "rustc 1.77.0-nightly (abc123 2024-01-15)"
    );

    // Round-trip verification
    let deserialized: Catalog = serde_json::from_str(&json)?;
    assert_eq!(deserialized.toolchain, Some(toolchain));

    append_to_log(&log, "Toolchain info serialization verified")?;

    Ok(())
}

/// Test catalog without toolchain information (field should be omitted).
#[test]
fn test_catalog_without_toolchain() -> Result<()> {
    let tmp = TempDir::new()?;
    let log = unique_log(&tmp, "catalog-no-toolchain");

    append_to_log(&log, "Testing catalog without toolchain info...")?;

    let catalog = Catalog::new();

    let json = serde_json::to_string_pretty(&catalog)?;
    append_to_log(&log, &format!("Serialized JSON:\n{}", json))?;

    let json_value: serde_json::Value = serde_json::from_str(&json)?;

    // Verify toolchain is NOT present (due to skip_serializing_if)
    assert!(
        json_value.get("toolchain").is_none(),
        "toolchain should be omitted when None"
    );

    append_to_log(&log, "Toolchain correctly omitted when None")?;

    Ok(())
}

// =============================================================================
// Test: Catalog Builder Methods
// =============================================================================

/// Test Catalog::add_entry method.
#[test]
fn test_catalog_add_entry() -> Result<()> {
    let tmp = TempDir::new()?;
    let log = unique_log(&tmp, "catalog-add-entry");

    append_to_log(&log, "Testing Catalog::add_entry...")?;

    let mut catalog = Catalog::new();
    assert!(catalog.is_empty(), "New catalog should be empty");
    assert_eq!(catalog.len(), 0, "New catalog should have 0 entries");

    let entry1 = create_minimal_entry();
    catalog.add_entry(entry1.clone());

    assert!(
        !catalog.is_empty(),
        "Catalog should not be empty after adding"
    );
    assert_eq!(catalog.len(), 1, "Catalog should have 1 entry");
    assert_eq!(catalog.entries[0], entry1, "Entry should match");

    let entry2 = create_fully_populated_entry();
    catalog.add_entry(entry2.clone());

    assert_eq!(catalog.len(), 2, "Catalog should have 2 entries");
    assert_eq!(catalog.entries[1], entry2, "Second entry should match");

    append_to_log(&log, "add_entry method verified")?;

    Ok(())
}

/// Test Catalog::new_with_entries method.
#[test]
fn test_catalog_new_with_entries() -> Result<()> {
    let tmp = TempDir::new()?;
    let log = unique_log(&tmp, "catalog-new-with-entries");

    append_to_log(&log, "Testing Catalog::new_with_entries...")?;

    let entries = vec![create_minimal_entry(), create_fully_populated_entry()];

    let catalog = Catalog::new_with_entries(entries.clone(), None);

    assert_eq!(catalog.len(), 2, "Should have 2 entries");
    assert_eq!(catalog.entries, entries, "Entries should match");
    assert!(catalog.toolchain.is_none(), "Toolchain should be None");

    append_to_log(&log, "new_with_entries method verified")?;

    Ok(())
}

// =============================================================================
// Test: Integration with Rustdoc JSON Parsing
// =============================================================================

/// Test conversion from TestFunction to CatalogEntry via rustdoc JSON.
#[test]
fn test_catalog_from_rustdoc_json() -> Result<()> {
    let tmp = TempDir::new()?;
    let log = unique_log(&tmp, "catalog-from-rustdoc");

    append_to_log(&log, "Testing catalog creation from rustdoc JSON...")?;

    let json_path = tmp.path().join("test_crate.json");
    fs::write(&json_path, create_rustdoc_json_with_test())?;

    let krate = match parse_rustdoc_json(&json_path) {
        Ok(k) => k,
        Err(e) => {
            append_to_log(&log, &format!("Parse error: {e}"))?;
            panic_with_log("Failed to parse fixture JSON", &log);
        }
    };

    append_to_log(&log, "Parsed JSON successfully")?;

    let tests = find_all_tests(&krate);
    assert_eq!(tests.len(), 1, "Should find exactly 1 test");

    // Convert to catalog
    let catalog = Catalog::from_tests(tests, "test_crate", "lib", "test_crate", None);

    assert_eq!(catalog.len(), 1, "Catalog should have 1 entry");

    let entry = &catalog.entries[0];
    append_to_log(&log, &format!("Entry ID: {}", entry.id))?;

    // Verify the entry
    assert_eq!(entry.package, "test_crate");
    assert_eq!(entry.target_kind, "lib");
    assert_eq!(entry.target_name, "test_crate");
    assert!(entry.path.contains("test_catalog_integration"));
    assert_eq!(
        entry.summary,
        Some("Test the catalog integration.".to_string())
    );
    assert_eq!(entry.tags, vec!["integration"]);
    assert_eq!(entry.owner, Some("platform-team".to_string()));
    assert_eq!(entry.timeout, Some("5s".to_string()));
    assert!(entry.attrs.ignore, "Test should be ignored");
    assert_eq!(entry.origin, Origin::Rustdoc);

    // Verify source location
    if let Some(source) = &entry.source {
        assert_eq!(source.file, PathBuf::from("src/lib.rs"));
        assert_eq!(source.line, 10);
    } else {
        panic!("Expected source location to be present");
    }

    append_to_log(&log, "Catalog entry from rustdoc JSON verified")?;

    // Serialize and verify
    let json = serde_json::to_string_pretty(&catalog)?;
    append_to_log(&log, &format!("Serialized catalog:\n{}", json))?;

    Ok(())
}

// =============================================================================
// Test: Origin Enum
// =============================================================================

/// Test Origin enum serialization.
#[test]
fn test_origin_serialization() -> Result<()> {
    let tmp = TempDir::new()?;
    let log = unique_log(&tmp, "origin-serialization");

    append_to_log(&log, "Testing Origin enum serialization...")?;

    // Rustdoc origin
    let rustdoc = Origin::Rustdoc;
    let json = serde_json::to_string(&rustdoc)?;
    assert_eq!(json, "\"rustdoc\"", "Rustdoc should serialize to 'rustdoc'");

    let deserialized: Origin = serde_json::from_str(&json)?;
    assert_eq!(deserialized, Origin::Rustdoc);

    // ExternalYaml origin
    let external = Origin::ExternalYaml;
    let json = serde_json::to_string(&external)?;
    assert_eq!(
        json, "\"external_yaml\"",
        "ExternalYaml should serialize to 'external_yaml'"
    );

    let deserialized: Origin = serde_json::from_str(&json)?;
    assert_eq!(deserialized, Origin::ExternalYaml);

    append_to_log(&log, "Origin serialization verified")?;

    Ok(())
}

// =============================================================================
// Test: Full Catalog Serialization Round-Trip
// =============================================================================

/// Test complete catalog serialization and deserialization.
#[test]
fn test_full_catalog_roundtrip() -> Result<()> {
    let tmp = TempDir::new()?;
    let log = unique_log(&tmp, "full-catalog-roundtrip");

    append_to_log(&log, "Testing full catalog round-trip...")?;

    let entries = vec![
        create_minimal_entry(),
        create_fully_populated_entry(),
        CatalogEntry {
            id: "other/test:tests::test_third".to_string(),
            id_hash: None,
            package: "other".to_string(),
            target_kind: "test".to_string(),
            target_name: "tests".to_string(),
            path: "test_third".to_string(),
            summary: Some("Third test".to_string()),
            details_markdown: None,
            tags: vec!["unit".to_string()],
            owner: None,
            ticket: None,
            timeout: Some("10s".to_string()),
            attrs: TestAttrs {
                ignore: false,
                should_panic: true,
            },
            source: None,
            origin: Origin::Rustdoc,
            origin_ref: None,
        },
    ];

    let toolchain = ToolchainInfo {
        channel: "stable".to_string(),
        rustc_version: Some("rustc 1.75.0".to_string()),
    };

    let catalog = Catalog::new_with_entries(entries.clone(), Some(toolchain.clone()));

    // Serialize
    let json = serde_json::to_string_pretty(&catalog)?;
    append_to_log(&log, &format!("Serialized catalog ({} bytes)", json.len()))?;

    // Deserialize
    let deserialized: Catalog = serde_json::from_str(&json)?;

    // Verify
    assert_eq!(deserialized.version, catalog.version);
    assert_eq!(deserialized.generated_at, catalog.generated_at);
    assert_eq!(deserialized.toolchain, catalog.toolchain);
    assert_eq!(deserialized.entries.len(), catalog.entries.len());

    for (orig, deser) in catalog.entries.iter().zip(deserialized.entries.iter()) {
        assert_eq!(orig, deser, "Entries should match after round-trip");
    }

    append_to_log(&log, "Full catalog round-trip verified")?;

    Ok(())
}

// =============================================================================
// Test: id_hash Field for CI Sharding
// =============================================================================

/// Test that catalog entries include id_hash when exported.
///
/// Verifies that the `id_hash` field is present and is a valid u64 when
/// the entry is serialized to JSON. This hash is used for deterministic
/// sharding in CI pipelines.
#[test]
fn test_catalog_includes_id_hash() -> Result<()> {
    let tmp = TempDir::new()?;
    let log = unique_log(&tmp, "catalog-includes-id-hash");

    append_to_log(&log, "Testing catalog includes id_hash field...")?;

    let mut entry = create_minimal_entry();
    // Compute and set the id_hash as would happen during export
    entry.id_hash = Some(entry.compute_id_hash());

    let json = serde_json::to_string_pretty(&entry)?;
    append_to_log(&log, &format!("Serialized JSON:\n{}", json))?;

    let json_value: serde_json::Value = serde_json::from_str(&json)?;

    // Verify id_hash is present
    assert!(
        json_value.get("id_hash").is_some(),
        "id_hash field should be present when populated"
    );

    // Verify it's a valid number
    let id_hash = json_value["id_hash"].as_u64().expect("id_hash should be a u64");
    assert!(id_hash > 0, "id_hash should be a non-zero value");

    append_to_log(&log, &format!("id_hash value: {}", id_hash))?;

    // Verify round-trip
    let deserialized: CatalogEntry = serde_json::from_str(&json)?;
    assert_eq!(
        deserialized.id_hash, entry.id_hash,
        "id_hash should round-trip correctly"
    );

    append_to_log(&log, "id_hash field verified")?;

    Ok(())
}

/// Test that id_hash is deterministic - same ID produces same hash.
///
/// This is critical for CI sharding because tests must consistently
/// be assigned to the same shard across different runs.
#[test]
fn test_id_hash_is_deterministic() -> Result<()> {
    let tmp = TempDir::new()?;
    let log = unique_log(&tmp, "id-hash-deterministic");

    append_to_log(&log, "Testing id_hash is deterministic...")?;

    let entry = create_fully_populated_entry();

    // Compute hash multiple times
    let hash1 = entry.compute_id_hash();
    let hash2 = entry.compute_id_hash();
    let hash3 = entry.compute_id_hash();

    assert_eq!(hash1, hash2, "Hash should be identical on multiple calls");
    assert_eq!(hash2, hash3, "Hash should be identical on multiple calls");

    append_to_log(
        &log,
        &format!("Hash value: {} (consistent across 3 calls)", hash1),
    )?;

    // Create an identical entry and verify it produces the same hash
    let entry_copy = create_fully_populated_entry();
    let hash_copy = entry_copy.compute_id_hash();

    assert_eq!(
        hash1, hash_copy,
        "Identical entries should produce identical hashes"
    );

    append_to_log(&log, "Determinism verified")?;

    Ok(())
}

/// Test that different IDs produce different hashes.
///
/// While hash collisions are possible, different IDs should generally
/// produce different hashes to enable proper test distribution.
#[test]
fn test_id_hash_differs_for_different_ids() -> Result<()> {
    let tmp = TempDir::new()?;
    let log = unique_log(&tmp, "id-hash-uniqueness");

    append_to_log(&log, "Testing id_hash differs for different IDs...")?;

    // Create entries with different IDs
    let entry1 = CatalogEntry {
        id: "crate_a/lib:crate_a::test_one".to_string(),
        id_hash: None,
        package: "crate_a".to_string(),
        target_kind: "lib".to_string(),
        target_name: "crate_a".to_string(),
        path: "test_one".to_string(),
        summary: None,
        details_markdown: None,
        tags: vec![],
        owner: None,
        ticket: None,
        timeout: None,
        attrs: TestAttrs::default(),
        source: None,
        origin: Origin::Rustdoc,
        origin_ref: None,
    };

    let entry2 = CatalogEntry {
        id: "crate_a/lib:crate_a::test_two".to_string(),
        id_hash: None,
        package: "crate_a".to_string(),
        target_kind: "lib".to_string(),
        target_name: "crate_a".to_string(),
        path: "test_two".to_string(),
        summary: None,
        details_markdown: None,
        tags: vec![],
        owner: None,
        ticket: None,
        timeout: None,
        attrs: TestAttrs::default(),
        source: None,
        origin: Origin::Rustdoc,
        origin_ref: None,
    };

    let entry3 = CatalogEntry {
        id: "crate_b/lib:crate_b::test_one".to_string(),
        id_hash: None,
        package: "crate_b".to_string(),
        target_kind: "lib".to_string(),
        target_name: "crate_b".to_string(),
        path: "test_one".to_string(),
        summary: None,
        details_markdown: None,
        tags: vec![],
        owner: None,
        ticket: None,
        timeout: None,
        attrs: TestAttrs::default(),
        source: None,
        origin: Origin::Rustdoc,
        origin_ref: None,
    };

    let hash1 = entry1.compute_id_hash();
    let hash2 = entry2.compute_id_hash();
    let hash3 = entry3.compute_id_hash();

    append_to_log(
        &log,
        &format!(
            "Hash values:\n  entry1: {}\n  entry2: {}\n  entry3: {}",
            hash1, hash2, hash3
        ),
    )?;

    assert_ne!(
        hash1, hash2,
        "Different test paths should produce different hashes"
    );
    assert_ne!(
        hash1, hash3,
        "Different packages should produce different hashes"
    );
    assert_ne!(
        hash2, hash3,
        "Different test paths in different packages should produce different hashes"
    );

    append_to_log(&log, "Hash uniqueness verified")?;

    Ok(())
}

/// Test that id_hash can be used for sharding calculations.
///
/// Demonstrates how the hash can distribute tests across shards.
#[test]
fn test_id_hash_sharding_distribution() -> Result<()> {
    let tmp = TempDir::new()?;
    let log = unique_log(&tmp, "id-hash-sharding");

    append_to_log(&log, "Testing id_hash sharding distribution...")?;

    // Create a set of test entries
    let test_ids = vec![
        "pkg/lib:pkg::test_1",
        "pkg/lib:pkg::test_2",
        "pkg/lib:pkg::test_3",
        "pkg/lib:pkg::test_4",
        "pkg/lib:pkg::test_5",
        "pkg/lib:pkg::test_6",
        "pkg/lib:pkg::test_7",
        "pkg/lib:pkg::test_8",
        "pkg/lib:pkg::test_9",
        "pkg/lib:pkg::test_10",
    ];

    let entries: Vec<CatalogEntry> = test_ids
        .iter()
        .map(|id| CatalogEntry {
            id: id.to_string(),
            id_hash: None,
            package: "pkg".to_string(),
            target_kind: "lib".to_string(),
            target_name: "pkg".to_string(),
            path: id.split("::").last().unwrap().to_string(),
            summary: None,
            details_markdown: None,
            tags: vec![],
            owner: None,
            ticket: None,
            timeout: None,
            attrs: TestAttrs::default(),
            source: None,
            origin: Origin::Rustdoc,
            origin_ref: None,
        })
        .collect();

    // Simulate sharding into 3 partitions
    let num_shards = 3u64;
    let mut shard_counts = [0usize; 3];

    for entry in &entries {
        let hash = entry.compute_id_hash();
        let shard = (hash % num_shards) as usize;
        shard_counts[shard] += 1;
        append_to_log(
            &log,
            &format!("  {} -> hash {} -> shard {}", entry.id, hash, shard + 1),
        )?;
    }

    append_to_log(
        &log,
        &format!(
            "Shard distribution: shard1={}, shard2={}, shard3={}",
            shard_counts[0], shard_counts[1], shard_counts[2]
        ),
    )?;

    // Verify all tests are assigned to some shard
    let total_assigned: usize = shard_counts.iter().sum();
    assert_eq!(
        total_assigned,
        entries.len(),
        "All tests should be assigned to a shard"
    );

    // Verify reasonable distribution (not all in one shard)
    // With 10 tests and 3 shards, we expect roughly 3-4 tests per shard
    // Allow some variance but not extreme imbalance
    for (i, &count) in shard_counts.iter().enumerate() {
        assert!(
            count > 0,
            "Shard {} should have at least one test (got {})",
            i + 1,
            count
        );
    }

    append_to_log(&log, "Sharding distribution verified")?;

    Ok(())
}
