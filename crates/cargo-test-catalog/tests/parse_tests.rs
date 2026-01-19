// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration tests for the `parse` module.
//!
//! These tests verify the JSON parsing functionality for rustdoc output files.
//! Tests use fixture JSON files created in temporary directories to simulate
//! the output of `cargo rustdoc --output-format json`.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::Result;
use tempfile::TempDir;

// Re-export the parse module types for testing
// Note: These are accessed via the binary crate's public module
use cargo_test_catalog::parse::{
    MAX_SUPPORTED_FORMAT_VERSION, MIN_SUPPORTED_FORMAT_VERSION, ParsedCrate, discover_json_files,
    has_attribute, iter_all_items, parse_all_workspace_json, parse_rustdoc_json,
    validate_rustdoc_json,
};

/// Append diagnostic output to a log file for post-mortem debugging.
///
/// Following the test writing guidelines: on failure, tests should print
/// the path and file size of relevant logs so developers can inspect them.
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

/// Create a minimal valid rustdoc JSON structure.
///
/// This creates a JSON string that matches the rustdoc_types::Crate schema
/// with the minimum required fields.
///
/// Note: The rustdoc-types schema has changed over time. Key fields:
/// - `root`: An Id (u32) pointing to the root module
/// - `target`: Required since format version 35+, contains target triple info
fn create_minimal_rustdoc_json(format_version: u32) -> String {
    serde_json::json!({
        "root": 0,
        "crate_version": "0.1.0",
        "includes_private": true,
        "index": {},
        "paths": {},
        "external_crates": {},
        "target": {
            "triple": "x86_64-unknown-linux-gnu",
            "target_features": []
        },
        "format_version": format_version
    })
    .to_string()
}

/// Create a rustdoc JSON structure with items including a test function.
///
/// This creates a more complete structure with:
/// - A root module
/// - A test function with `#[test]` attribute
/// - A regular function without test attribute
///
/// Note: Attributes use the `Attribute` enum format from rustdoc-types,
/// where unknown attributes like `#[test]` become `{"other": "#[test]"}`.
/// The Id type is a u32, so we use integers for IDs.
fn create_rustdoc_json_with_items() -> String {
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
                "docs": "Test crate documentation",
                "links": {},
                "attrs": [],
                "deprecation": null,
                "inner": {
                    "module": {
                        "is_crate": true,
                        "items": [1, 2],
                        "is_stripped": false
                    }
                }
            },
            "1": {
                "id": 1,
                "crate_id": 0,
                "name": "test_add_numbers",
                "span": null,
                "visibility": "default",
                "docs": "Tests that addition works correctly.",
                "links": {},
                "attrs": [{"other": "#[test]"}],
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
            },
            "2": {
                "id": 2,
                "crate_id": 0,
                "name": "add",
                "span": null,
                "visibility": "public",
                "docs": "Adds two numbers together.",
                "links": {},
                "attrs": [],
                "deprecation": null,
                "inner": {
                    "function": {
                        "sig": {
                            "inputs": [
                                ["a", {"primitive": "i32"}],
                                ["b", {"primitive": "i32"}]
                            ],
                            "output": {"primitive": "i32"},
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
            "0": {
                "crate_id": 0,
                "path": ["test_crate"],
                "kind": "module"
            },
            "1": {
                "crate_id": 0,
                "path": ["test_crate", "test_add_numbers"],
                "kind": "function"
            },
            "2": {
                "crate_id": 0,
                "path": ["test_crate", "add"],
                "kind": "function"
            }
        },
        "external_crates": {},
        "target": {
            "triple": "x86_64-unknown-linux-gnu",
            "target_features": []
        },
        "format_version": 36
    })
    .to_string()
}

/// Create a rustdoc JSON structure with multiple test functions and attributes.
///
/// Note: Attributes use the `Attribute` enum format from rustdoc-types,
/// where unknown attributes like `#[test]` become `{"other": "#[test]"}`.
/// The Id type is a u32, so we use integers for IDs.
fn create_rustdoc_json_with_multiple_tests() -> String {
    serde_json::json!({
        "root": 0,
        "crate_version": "1.0.0",
        "includes_private": true,
        "index": {
            "0": {
                "id": 0,
                "crate_id": 0,
                "name": "multi_test_crate",
                "span": null,
                "visibility": "public",
                "docs": null,
                "links": {},
                "attrs": [],
                "deprecation": null,
                "inner": {
                    "module": {
                        "is_crate": true,
                        "items": [1, 2, 3],
                        "is_stripped": false
                    }
                }
            },
            "1": {
                "id": 1,
                "crate_id": 0,
                "name": "test_basic",
                "span": null,
                "visibility": "default",
                "docs": "A basic test",
                "links": {},
                "attrs": [{"other": "#[test]"}],
                "deprecation": null,
                "inner": {
                    "function": {
                        "sig": { "inputs": [], "output": null, "is_c_variadic": false },
                        "generics": { "params": [], "where_predicates": [] },
                        "header": { "is_const": false, "is_unsafe": false, "is_async": false, "abi": "Rust" },
                        "has_body": true
                    }
                }
            },
            "2": {
                "id": 2,
                "crate_id": 0,
                "name": "test_ignored",
                "span": null,
                "visibility": "default",
                "docs": "An ignored test",
                "links": {},
                "attrs": [{"other": "#[test]"}, {"other": "#[ignore]"}],
                "deprecation": null,
                "inner": {
                    "function": {
                        "sig": { "inputs": [], "output": null, "is_c_variadic": false },
                        "generics": { "params": [], "where_predicates": [] },
                        "header": { "is_const": false, "is_unsafe": false, "is_async": false, "abi": "Rust" },
                        "has_body": true
                    }
                }
            },
            "3": {
                "id": 3,
                "crate_id": 0,
                "name": "test_should_panic",
                "span": null,
                "visibility": "default",
                "docs": "A test that should panic",
                "links": {},
                "attrs": [{"other": "#[test]"}, {"other": "#[should_panic(expected = \"error\")]"}],
                "deprecation": null,
                "inner": {
                    "function": {
                        "sig": { "inputs": [], "output": null, "is_c_variadic": false },
                        "generics": { "params": [], "where_predicates": [] },
                        "header": { "is_const": false, "is_unsafe": false, "is_async": false, "abi": "Rust" },
                        "has_body": true
                    }
                }
            }
        },
        "paths": {
            "0": { "crate_id": 0, "path": ["multi_test_crate"], "kind": "module" },
            "1": { "crate_id": 0, "path": ["multi_test_crate", "test_basic"], "kind": "function" },
            "2": { "crate_id": 0, "path": ["multi_test_crate", "test_ignored"], "kind": "function" },
            "3": { "crate_id": 0, "path": ["multi_test_crate", "test_should_panic"], "kind": "function" }
        },
        "external_crates": {},
        "target": {
            "triple": "x86_64-unknown-linux-gnu",
            "target_features": []
        },
        "format_version": 36
    })
    .to_string()
}

// =============================================================================
// Test: Parse simple crate JSON
// =============================================================================

/// Test that we can parse a minimal valid rustdoc JSON file.
///
/// This test verifies:
/// - A fixture JSON file with minimal fields can be parsed
/// - The parsed structure contains expected values
/// - Items can be iterated from the parsed crate
#[test]
fn test_parse_simple_crate_json() -> Result<()> {
    let tmp = TempDir::new()?;
    let log = unique_log(&tmp, "parse-simple-crate");

    append_to_log(&log, "Creating minimal rustdoc JSON fixture...")?;

    // Create a fixture JSON file
    let json_path = tmp.path().join("simple_crate.json");
    let json_content = create_minimal_rustdoc_json(36);
    fs::write(&json_path, &json_content)?;

    append_to_log(&log, &format!("Wrote JSON to: {}", json_path.display()))?;

    // Parse the JSON file
    let krate = match parse_rustdoc_json(&json_path) {
        Ok(k) => k,
        Err(e) => {
            append_to_log(&log, &format!("Parse error: {e}"))?;
            panic_with_log("Failed to parse simple rustdoc JSON", &log);
        }
    };

    append_to_log(&log, "Successfully parsed JSON")?;

    // Verify the structure
    assert_eq!(
        krate.crate_version.as_deref(),
        Some("0.1.0"),
        "Crate version should be 0.1.0"
    );
    assert!(krate.includes_private, "includes_private should be true");
    assert_eq!(krate.format_version, 36, "Format version should be 36");
    assert!(
        krate.index.is_empty(),
        "Minimal JSON should have empty index"
    );

    // Verify items can be iterated (empty in this case)
    let items: Vec<_> = iter_all_items(&krate).collect();
    assert!(items.is_empty(), "Empty index should yield no items");

    append_to_log(&log, "All assertions passed")?;

    Ok(())
}

/// Test that we can parse a rustdoc JSON file with items and iterate over them.
#[test]
fn test_parse_crate_json_with_items() -> Result<()> {
    let tmp = TempDir::new()?;
    let log = unique_log(&tmp, "parse-crate-with-items");

    append_to_log(&log, "Creating rustdoc JSON with items...")?;

    let json_path = tmp.path().join("crate_with_items.json");
    let json_content = create_rustdoc_json_with_items();
    fs::write(&json_path, &json_content)?;

    let krate = match parse_rustdoc_json(&json_path) {
        Ok(k) => k,
        Err(e) => {
            append_to_log(&log, &format!("Parse error: {e}"))?;
            panic_with_log("Failed to parse rustdoc JSON with items", &log);
        }
    };

    // Verify the structure has items
    assert_eq!(
        krate.index.len(),
        3,
        "Should have 3 items (module + 2 functions)"
    );

    // Verify items can be iterated
    let items: Vec<_> = iter_all_items(&krate).collect();
    assert_eq!(items.len(), 3, "Iterator should yield 3 items");

    // Find specific items by name
    let test_fn = items.iter().find(|(_, item)| item.name.as_deref() == Some("test_add_numbers"));
    assert!(test_fn.is_some(), "Should find test_add_numbers function");

    let add_fn = items.iter().find(|(_, item)| item.name.as_deref() == Some("add"));
    assert!(add_fn.is_some(), "Should find add function");

    // Verify test attribute detection
    let (_, test_item) = test_fn.unwrap();
    assert!(
        has_attribute(test_item, "test"),
        "test_add_numbers should have #[test] attribute"
    );

    let (_, add_item) = add_fn.unwrap();
    assert!(
        !has_attribute(add_item, "test"),
        "add function should NOT have #[test] attribute"
    );

    append_to_log(&log, "All assertions passed")?;

    Ok(())
}

// =============================================================================
// Test: Parse workspace with multiple JSON files
// =============================================================================

/// Test that multiple JSON files in a workspace are discovered and parsed.
///
/// This test verifies:
/// - Multiple JSON files are discovered in target/doc/
/// - All discovered files are successfully parsed
/// - The parsed results contain correct data from each file
#[test]
fn test_parse_workspace_multiple_json_files() -> Result<()> {
    let tmp = TempDir::new()?;
    let log = unique_log(&tmp, "parse-workspace-multiple");

    append_to_log(
        &log,
        "Creating workspace structure with multiple JSON files...",
    )?;

    // Create target/doc directory structure
    let doc_dir = tmp.path().join("target").join("doc");
    fs::create_dir_all(&doc_dir)?;

    // Create multiple JSON files simulating different crates
    let crate_a_json = create_minimal_rustdoc_json(36);
    let crate_b_json = create_rustdoc_json_with_items();
    let crate_c_json = create_rustdoc_json_with_multiple_tests();

    fs::write(doc_dir.join("crate_a.json"), &crate_a_json)?;
    fs::write(doc_dir.join("crate_b.json"), &crate_b_json)?;
    fs::write(doc_dir.join("crate_c.json"), &crate_c_json)?;

    append_to_log(&log, "Created 3 JSON files in target/doc/")?;

    // Discover JSON files
    let discovered = discover_json_files(tmp.path())?;
    assert_eq!(discovered.len(), 3, "Should discover 3 JSON files");

    append_to_log(&log, &format!("Discovered {} JSON files", discovered.len()))?;

    // Verify files are sorted alphabetically
    assert!(
        discovered[0].ends_with("crate_a.json"),
        "First file should be crate_a.json"
    );
    assert!(
        discovered[1].ends_with("crate_b.json"),
        "Second file should be crate_b.json"
    );
    assert!(
        discovered[2].ends_with("crate_c.json"),
        "Third file should be crate_c.json"
    );

    // Parse all workspace JSON
    let parsed = match parse_all_workspace_json(tmp.path()) {
        Ok(p) => p,
        Err(e) => {
            append_to_log(&log, &format!("Parse error: {e}"))?;
            panic_with_log("Failed to parse all workspace JSON files", &log);
        }
    };

    assert_eq!(parsed.len(), 3, "Should parse 3 crates");

    // Verify each parsed crate
    for pc in &parsed {
        append_to_log(
            &log,
            &format!(
                "Parsed: {} ({} items)",
                pc.path.display(),
                pc.krate.index.len()
            ),
        )?;
    }

    // Verify specific crate content
    let crate_a = parsed.iter().find(|pc| pc.path.ends_with("crate_a.json")).unwrap();
    assert!(
        crate_a.krate.index.is_empty(),
        "crate_a should have empty index"
    );

    let crate_b = parsed.iter().find(|pc| pc.path.ends_with("crate_b.json")).unwrap();
    assert_eq!(crate_b.krate.index.len(), 3, "crate_b should have 3 items");

    let crate_c = parsed.iter().find(|pc| pc.path.ends_with("crate_c.json")).unwrap();
    assert_eq!(crate_c.krate.index.len(), 4, "crate_c should have 4 items");

    append_to_log(&log, "All assertions passed")?;

    Ok(())
}

/// Test that non-JSON files in target/doc are ignored.
#[test]
fn test_discover_ignores_non_json_files() -> Result<()> {
    let tmp = TempDir::new()?;
    let doc_dir = tmp.path().join("target").join("doc");
    fs::create_dir_all(&doc_dir)?;

    // Create a mix of files
    fs::write(doc_dir.join("crate.json"), create_minimal_rustdoc_json(36))?;
    fs::write(doc_dir.join("index.html"), "<html></html>")?;
    fs::write(doc_dir.join("style.css"), "body {}")?;
    fs::write(doc_dir.join("search-index.js"), "var searchIndex = {};")?;

    let discovered = discover_json_files(tmp.path())?;

    assert_eq!(discovered.len(), 1, "Should only discover 1 JSON file");
    assert!(
        discovered[0].ends_with("crate.json"),
        "Should find crate.json"
    );

    Ok(())
}

// =============================================================================
// Test: Schema mismatch handling
// =============================================================================

/// Test that parsing handles invalid JSON gracefully with clear error messages.
#[test]
fn test_parse_handles_invalid_json_gracefully() -> Result<()> {
    let tmp = TempDir::new()?;
    let log = unique_log(&tmp, "parse-invalid-json");

    // Test 1: Completely invalid JSON syntax
    let invalid_json_path = tmp.path().join("invalid.json");
    fs::write(&invalid_json_path, "{ this is not valid json }")?;

    let result = parse_rustdoc_json(&invalid_json_path);
    assert!(result.is_err(), "Should fail on invalid JSON syntax");

    let err = result.unwrap_err();
    let err_string = err.to_string().to_lowercase();
    append_to_log(&log, &format!("Invalid JSON error: {err}"))?;

    // Error should mention the file path or indicate a JSON parsing issue
    assert!(
        err_string.contains("json") || err_string.contains("parse"),
        "Error should mention JSON parsing issue, got: {err_string}"
    );

    // Test 2: Empty file
    let empty_path = tmp.path().join("empty.json");
    fs::write(&empty_path, "")?;

    let result = parse_rustdoc_json(&empty_path);
    assert!(result.is_err(), "Should fail on empty file");
    append_to_log(&log, &format!("Empty file error: {}", result.unwrap_err()))?;

    // Test 3: Valid JSON but wrong structure
    let wrong_structure_path = tmp.path().join("wrong_structure.json");
    fs::write(&wrong_structure_path, r#"{"foo": "bar", "baz": 123}"#)?;

    let result = parse_rustdoc_json(&wrong_structure_path);
    assert!(
        result.is_err(),
        "Should fail on valid JSON with missing required fields"
    );
    let err = result.unwrap_err();
    append_to_log(&log, &format!("Wrong structure error: {err}"))?;

    append_to_log(&log, "All invalid JSON cases handled gracefully")?;

    Ok(())
}

/// Test that parsing handles missing required fields gracefully.
#[test]
fn test_parse_handles_missing_required_fields() -> Result<()> {
    let tmp = TempDir::new()?;
    let log = unique_log(&tmp, "parse-missing-fields");

    // Create JSON with some rustdoc fields but missing others
    let incomplete_json = serde_json::json!({
        "root": "0:0:0",
        // Missing: crate_version, includes_private, index, paths, external_crates, format_version
    })
    .to_string();

    let json_path = tmp.path().join("incomplete.json");
    fs::write(&json_path, &incomplete_json)?;

    let result = parse_rustdoc_json(&json_path);
    assert!(
        result.is_err(),
        "Should fail when required fields are missing"
    );

    let err = result.unwrap_err();
    append_to_log(&log, &format!("Missing fields error: {err}"))?;

    // The error should be descriptive
    let err_string = err.to_string();
    assert!(!err_string.is_empty(), "Error message should not be empty");

    Ok(())
}

/// Test that format version validation works correctly.
#[test]
fn test_format_version_validation() -> Result<()> {
    let tmp = TempDir::new()?;
    let log = unique_log(&tmp, "format-version-validation");

    // Test with a version within the supported range
    let valid_path = tmp.path().join("valid_version.json");
    fs::write(&valid_path, create_minimal_rustdoc_json(36))?;

    let result = validate_rustdoc_json(&valid_path)?;
    assert_eq!(result, Some(36), "Should detect format version 36");
    append_to_log(&log, "Version 36 validated successfully")?;

    // Test with minimum supported version
    let min_path = tmp.path().join("min_version.json");
    fs::write(
        &min_path,
        create_minimal_rustdoc_json(MIN_SUPPORTED_FORMAT_VERSION),
    )?;

    let result = validate_rustdoc_json(&min_path)?;
    assert_eq!(
        result,
        Some(MIN_SUPPORTED_FORMAT_VERSION),
        "Should detect minimum supported version"
    );
    append_to_log(
        &log,
        &format!("Minimum version {} validated", MIN_SUPPORTED_FORMAT_VERSION),
    )?;

    // Test with maximum supported version
    let max_path = tmp.path().join("max_version.json");
    fs::write(
        &max_path,
        create_minimal_rustdoc_json(MAX_SUPPORTED_FORMAT_VERSION),
    )?;

    let result = validate_rustdoc_json(&max_path)?;
    assert_eq!(
        result,
        Some(MAX_SUPPORTED_FORMAT_VERSION),
        "Should detect maximum supported version"
    );
    append_to_log(
        &log,
        &format!("Maximum version {} validated", MAX_SUPPORTED_FORMAT_VERSION),
    )?;

    // Test with non-rustdoc JSON (no format_version)
    let non_rustdoc_path = tmp.path().join("non_rustdoc.json");
    fs::write(&non_rustdoc_path, r#"{"foo": "bar"}"#)?;

    let result = validate_rustdoc_json(&non_rustdoc_path)?;
    assert_eq!(result, None, "Should return None for non-rustdoc JSON");
    append_to_log(&log, "Non-rustdoc JSON correctly identified")?;

    Ok(())
}

/// Test that very old format versions produce a warning but may still parse.
///
/// Note: This test verifies behavior, not specific version compatibility.
/// The parser should attempt to parse even with version mismatches.
#[test]
fn test_old_format_version_handling() -> Result<()> {
    let tmp = TempDir::new()?;
    let log = unique_log(&tmp, "old-format-version");

    // Create JSON with a very old format version
    let old_version_json = create_minimal_rustdoc_json(1); // Very old version
    let json_path = tmp.path().join("old_version.json");
    fs::write(&json_path, &old_version_json)?;

    // Parsing should still work (with a warning printed to stderr)
    // The warning is printed by parse_rustdoc_json, not captured here
    let result = parse_rustdoc_json(&json_path);

    // The parse may succeed or fail depending on schema compatibility
    // What's important is that it handles the situation gracefully
    append_to_log(
        &log,
        &format!(
            "Old version parse result: {}",
            if result.is_ok() { "success" } else { "error" }
        ),
    )?;

    if let Ok(krate) = result {
        assert_eq!(krate.format_version, 1, "Should preserve format version");
    }

    Ok(())
}

// =============================================================================
// Test: Attribute detection
// =============================================================================

/// Test that has_attribute correctly detects various test attributes.
#[test]
fn test_attribute_detection_various_attributes() -> Result<()> {
    let tmp = TempDir::new()?;
    let log = unique_log(&tmp, "attribute-detection");

    let json_path = tmp.path().join("multi_attrs.json");
    fs::write(&json_path, create_rustdoc_json_with_multiple_tests())?;

    let krate = parse_rustdoc_json(&json_path)?;

    // Find test_basic - should have only #[test]
    let test_basic = iter_all_items(&krate)
        .find(|(_, item)| item.name.as_deref() == Some("test_basic"))
        .map(|(_, item)| item)
        .expect("Should find test_basic");

    assert!(
        has_attribute(test_basic, "test"),
        "test_basic should have #[test]"
    );
    assert!(
        !has_attribute(test_basic, "ignore"),
        "test_basic should NOT have #[ignore]"
    );
    assert!(
        !has_attribute(test_basic, "should_panic"),
        "test_basic should NOT have #[should_panic]"
    );
    append_to_log(&log, "test_basic attributes verified")?;

    // Find test_ignored - should have #[test] and #[ignore]
    let test_ignored = iter_all_items(&krate)
        .find(|(_, item)| item.name.as_deref() == Some("test_ignored"))
        .map(|(_, item)| item)
        .expect("Should find test_ignored");

    assert!(
        has_attribute(test_ignored, "test"),
        "test_ignored should have #[test]"
    );
    assert!(
        has_attribute(test_ignored, "ignore"),
        "test_ignored should have #[ignore]"
    );
    append_to_log(&log, "test_ignored attributes verified")?;

    // Find test_should_panic - should have #[test] and #[should_panic]
    let test_should_panic = iter_all_items(&krate)
        .find(|(_, item)| item.name.as_deref() == Some("test_should_panic"))
        .map(|(_, item)| item)
        .expect("Should find test_should_panic");

    assert!(
        has_attribute(test_should_panic, "test"),
        "test_should_panic should have #[test]"
    );
    assert!(
        has_attribute(test_should_panic, "should_panic"),
        "test_should_panic should have #[should_panic]"
    );
    append_to_log(&log, "test_should_panic attributes verified")?;

    append_to_log(&log, "All attribute detection tests passed")?;

    Ok(())
}

// =============================================================================
// Test: Empty and edge cases
// =============================================================================

/// Test handling of empty workspace (no target/doc directory).
#[test]
fn test_empty_workspace_handling() -> Result<()> {
    let tmp = TempDir::new()?;

    // No target/doc directory
    let discovered = discover_json_files(tmp.path())?;
    assert!(
        discovered.is_empty(),
        "Should return empty vec for missing target/doc"
    );

    let parsed = parse_all_workspace_json(tmp.path())?;
    assert!(
        parsed.is_empty(),
        "Should return empty vec when no JSON files exist"
    );

    Ok(())
}

/// Test handling of target/doc directory with no JSON files.
#[test]
fn test_doc_directory_without_json_files() -> Result<()> {
    let tmp = TempDir::new()?;
    let doc_dir = tmp.path().join("target").join("doc");
    fs::create_dir_all(&doc_dir)?;

    // Create only non-JSON files
    fs::write(doc_dir.join("index.html"), "<html></html>")?;

    let discovered = discover_json_files(tmp.path())?;
    assert!(
        discovered.is_empty(),
        "Should return empty vec when no JSON files exist"
    );

    let parsed = parse_all_workspace_json(tmp.path())?;
    assert!(
        parsed.is_empty(),
        "Should return empty vec when no JSON files exist"
    );

    Ok(())
}

/// Test that ParsedCrate struct contains correct data.
#[test]
fn test_parsed_crate_struct_integrity() -> Result<()> {
    let tmp = TempDir::new()?;
    let doc_dir = tmp.path().join("target").join("doc");
    fs::create_dir_all(&doc_dir)?;

    let json_content = create_rustdoc_json_with_items();
    let json_path = doc_dir.join("my_crate.json");
    fs::write(&json_path, &json_content)?;

    let parsed = parse_all_workspace_json(tmp.path())?;
    assert_eq!(parsed.len(), 1, "Should parse exactly 1 crate");

    let pc: &ParsedCrate = &parsed[0];

    // Verify path is absolute and correct
    assert!(pc.path.is_absolute() || pc.path.ends_with("my_crate.json"));

    // Verify krate data
    assert_eq!(pc.krate.crate_version.as_deref(), Some("0.1.0"));
    assert_eq!(pc.krate.index.len(), 3);
    assert_eq!(pc.krate.format_version, 36);

    Ok(())
}
