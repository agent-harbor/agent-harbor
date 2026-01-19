// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration tests for documentation extraction functionality.
//!
//! These tests verify that documentation comments are correctly extracted from
//! test functions in rustdoc JSON output and parsed into summary and details.
//!
//! The tests use the rustdoc JSON format as documented in the rustdoc-types crate:
//! https://docs.rs/rustdoc-types
//!
//! # Test Coverage
//!
//! - Single line doc comments
//! - Multi-line doc comments with summary and details
//! - Empty or missing doc comments
//! - Whitespace handling and trimming
//! - Integration with find_all_tests()

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::Result;
use tempfile::TempDir;

use cargo_test_catalog::parse::parse_rustdoc_json;
use cargo_test_catalog::test_discovery::{DocComment, extract_docs, find_all_tests};

/// Append diagnostic output to a log file for post-mortem debugging.
///
/// Following test writing guidelines: on failure, tests should print
/// the path and file size of relevant logs.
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
// Fixture JSON Creation Helpers
// =============================================================================

/// Create a rustdoc JSON with a test function that has a single-line doc comment.
///
/// Simulates a test function with a doc comment like:
/// `/// This is a simple test.`
fn create_json_with_single_line_doc() -> String {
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
                "name": "simple_test",
                "span": {
                    "filename": "src/lib.rs",
                    "begin": [10, 1],
                    "end": [12, 2]
                },
                "visibility": "default",
                "docs": "This is a simple test.",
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
            }
        },
        "paths": {
            "0": { "crate_id": 0, "path": ["test_crate"], "kind": "module" },
            "1": { "crate_id": 0, "path": ["test_crate", "simple_test"], "kind": "function" }
        },
        "external_crates": {},
        "target": { "triple": "x86_64-unknown-linux-gnu", "target_features": [] },
        "format_version": 36
    })
    .to_string()
}

/// Create a rustdoc JSON with a test function that has multi-line documentation.
///
/// Simulates a test function with multi-line doc comments:
/// - First line: `/// This is the summary line.`
/// - Blank line separator
/// - Additional detail lines
fn create_json_with_multiline_doc() -> String {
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
                "name": "detailed_test",
                "span": {
                    "filename": "src/lib.rs",
                    "begin": [20, 1],
                    "end": [30, 2]
                },
                "visibility": "default",
                "docs": "This is the summary line.\n\nThis is additional detail about the test.\nIt can span multiple lines.",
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
            }
        },
        "paths": {
            "0": { "crate_id": 0, "path": ["test_crate"], "kind": "module" },
            "1": { "crate_id": 0, "path": ["test_crate", "detailed_test"], "kind": "function" }
        },
        "external_crates": {},
        "target": { "triple": "x86_64-unknown-linux-gnu", "target_features": [] },
        "format_version": 36
    })
    .to_string()
}

/// Create a rustdoc JSON with test functions that have empty or no doc comments.
///
/// Includes:
/// - A test with no doc comment at all (docs: null)
/// - A test with only whitespace doc comment (docs: "   ")
fn create_json_with_empty_docs() -> String {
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
                        "items": [1, 2],
                        "is_stripped": false
                    }
                }
            },
            "1": {
                "id": 1,
                "crate_id": 0,
                "name": "test_no_docs",
                "span": null,
                "visibility": "default",
                "docs": null,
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
                "name": "test_whitespace_only_docs",
                "span": null,
                "visibility": "default",
                "docs": "   \n   \n   ",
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
            }
        },
        "paths": {
            "0": { "crate_id": 0, "path": ["test_crate"], "kind": "module" },
            "1": { "crate_id": 0, "path": ["test_crate", "test_no_docs"], "kind": "function" },
            "2": { "crate_id": 0, "path": ["test_crate", "test_whitespace_only_docs"], "kind": "function" }
        },
        "external_crates": {},
        "target": { "triple": "x86_64-unknown-linux-gnu", "target_features": [] },
        "format_version": 36
    })
    .to_string()
}

/// Create a rustdoc JSON with a test that has markdown formatting in docs.
///
/// Simulates a test function with markdown in docs:
/// - Summary with backticks and bold: `Test the \`calculate_sum\` function with **large** values.`
/// - Bullet list of test verification points
fn create_json_with_markdown_docs() -> String {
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
                "name": "test_with_markdown",
                "span": null,
                "visibility": "default",
                "docs": "Test the `calculate_sum` function with **large** values.\n\nThis test verifies that:\n- Overflow is handled correctly\n- Results are accurate",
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
            }
        },
        "paths": {
            "0": { "crate_id": 0, "path": ["test_crate"], "kind": "module" },
            "1": { "crate_id": 0, "path": ["test_crate", "test_with_markdown"], "kind": "function" }
        },
        "external_crates": {},
        "target": { "triple": "x86_64-unknown-linux-gnu", "target_features": [] },
        "format_version": 36
    })
    .to_string()
}

// =============================================================================
// Test: Extract single line summary
// =============================================================================

/// Test that a single-line doc comment is correctly extracted.
///
/// Verifies:
/// - Summary should be "This is a simple test."
/// - Details should also be "This is a simple test."
/// - Raw should contain the original doc string
#[test]
fn test_extract_single_line_summary() -> Result<()> {
    let tmp = TempDir::new()?;
    let log = unique_log(&tmp, "single-line-doc");

    append_to_log(&log, "Creating fixture with single-line doc comment...")?;

    let json_path = tmp.path().join("single_line_doc.json");
    fs::write(&json_path, create_json_with_single_line_doc())?;

    let krate = match parse_rustdoc_json(&json_path) {
        Ok(k) => k,
        Err(e) => {
            append_to_log(&log, &format!("Parse error: {e}"))?;
            panic_with_log("Failed to parse fixture JSON", &log);
        }
    };

    append_to_log(&log, "Parsed JSON successfully")?;

    // Find the test function and extract docs
    let tests = find_all_tests(&krate);
    assert_eq!(tests.len(), 1, "Should find exactly 1 test");

    let test = &tests[0];
    assert_eq!(test.name, "simple_test");
    append_to_log(&log, &format!("Found test: {}", test.name))?;

    // Verify the docs
    let docs = &test.docs;

    // Summary should be "This is a simple test."
    assert_eq!(
        docs.summary,
        Some("This is a simple test.".to_string()),
        "Summary should match the single-line doc comment"
    );
    append_to_log(&log, &format!("Summary: {:?}", docs.summary))?;

    // Details should also be the same for a single line
    assert_eq!(
        docs.details_markdown,
        Some("This is a simple test.".to_string()),
        "Details should match for single-line doc"
    );
    append_to_log(&log, &format!("Details: {:?}", docs.details_markdown))?;

    // Raw should be present
    assert!(docs.raw.is_some(), "Raw should be present");
    append_to_log(&log, "Raw docs present")?;

    Ok(())
}

// =============================================================================
// Test: Extract multiline doc with details
// =============================================================================

/// Test that multi-line doc comments are correctly parsed into summary and details.
///
/// Verifies:
/// - Summary should be "This is the summary line."
/// - Details should include all content
#[test]
fn test_extract_multiline_with_details() -> Result<()> {
    let tmp = TempDir::new()?;
    let log = unique_log(&tmp, "multiline-doc");

    append_to_log(&log, "Creating fixture with multi-line doc comment...")?;

    let json_path = tmp.path().join("multiline_doc.json");
    fs::write(&json_path, create_json_with_multiline_doc())?;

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

    let test = &tests[0];
    assert_eq!(test.name, "detailed_test");
    append_to_log(&log, &format!("Found test: {}", test.name))?;

    let docs = &test.docs;

    // Summary should be just the first line
    assert_eq!(
        docs.summary,
        Some("This is the summary line.".to_string()),
        "Summary should be the first non-empty line"
    );
    append_to_log(&log, &format!("Summary: {:?}", docs.summary))?;

    // Details should include all content
    let details = docs.details_markdown.as_ref().expect("Details should be present");
    assert!(
        details.contains("This is the summary line."),
        "Details should include summary"
    );
    assert!(
        details.contains("This is additional detail about the test."),
        "Details should include additional content"
    );
    assert!(
        details.contains("It can span multiple lines."),
        "Details should include all lines"
    );
    append_to_log(&log, &format!("Details length: {} chars", details.len()))?;

    Ok(())
}

// =============================================================================
// Test: Extract empty docs returns None
// =============================================================================

/// Test that empty or missing doc comments return None for summary.
///
/// Verifies:
/// - Test with no doc comment at all returns None for summary
/// - Test with only whitespace doc comment returns None for summary
#[test]
fn test_extract_empty_docs_returns_none() -> Result<()> {
    let tmp = TempDir::new()?;
    let log = unique_log(&tmp, "empty-docs");

    append_to_log(&log, "Creating fixture with empty/missing doc comments...")?;

    let json_path = tmp.path().join("empty_docs.json");
    fs::write(&json_path, create_json_with_empty_docs())?;

    let krate = match parse_rustdoc_json(&json_path) {
        Ok(k) => k,
        Err(e) => {
            append_to_log(&log, &format!("Parse error: {e}"))?;
            panic_with_log("Failed to parse fixture JSON", &log);
        }
    };

    append_to_log(&log, "Parsed JSON successfully")?;

    let tests = find_all_tests(&krate);
    assert_eq!(tests.len(), 2, "Should find 2 tests");

    // Test with no doc comment at all
    let test_no_docs = tests
        .iter()
        .find(|t| t.name == "test_no_docs")
        .expect("Should find test_no_docs");

    assert!(
        test_no_docs.docs.summary.is_none(),
        "Test with no docs should have None summary"
    );
    assert!(
        test_no_docs.docs.details_markdown.is_none(),
        "Test with no docs should have None details"
    );
    append_to_log(
        &log,
        "test_no_docs correctly has None for summary and details",
    )?;

    // Test with only whitespace doc comment
    let test_whitespace = tests
        .iter()
        .find(|t| t.name == "test_whitespace_only_docs")
        .expect("Should find test_whitespace_only_docs");

    assert!(
        test_whitespace.docs.summary.is_none(),
        "Test with whitespace-only docs should have None summary"
    );
    assert!(
        test_whitespace.docs.details_markdown.is_none(),
        "Test with whitespace-only docs should have None details"
    );
    append_to_log(
        &log,
        "test_whitespace_only_docs correctly has None for summary and details",
    )?;

    Ok(())
}

// =============================================================================
// Test: Markdown formatting is preserved in details
// =============================================================================

/// Test that markdown formatting is preserved in details_markdown.
///
/// Verifies:
/// - Backticks, bold markers, and other markdown are preserved in details
/// - The summary is extracted correctly even with markdown
#[test]
fn test_markdown_preserved_in_details() -> Result<()> {
    let tmp = TempDir::new()?;
    let log = unique_log(&tmp, "markdown-docs");

    append_to_log(&log, "Creating fixture with markdown formatting...")?;

    let json_path = tmp.path().join("markdown_docs.json");
    fs::write(&json_path, create_json_with_markdown_docs())?;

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

    let test = &tests[0];
    let docs = &test.docs;

    // Summary should be extracted (with markdown preserved)
    let summary = docs.summary.as_ref().expect("Summary should be present");
    assert!(
        summary.contains("`calculate_sum`"),
        "Summary should preserve backticks"
    );
    assert!(
        summary.contains("**large**"),
        "Summary should preserve bold markers"
    );
    append_to_log(&log, &format!("Summary with markdown: {}", summary))?;

    // Details should preserve all markdown
    let details = docs.details_markdown.as_ref().expect("Details should be present");
    assert!(
        details.contains("- Overflow is handled correctly"),
        "Details should preserve list markers"
    );
    assert!(
        details.contains("- Results are accurate"),
        "Details should preserve all list items"
    );
    append_to_log(&log, "Markdown formatting preserved in details")?;

    Ok(())
}

// =============================================================================
// Test: Direct extract_docs function
// =============================================================================

/// Test the extract_docs function directly on rustdoc items.
///
/// This verifies the lower-level extraction function works correctly
/// when called directly on items from the rustdoc index.
#[test]
fn test_extract_docs_direct() -> Result<()> {
    let tmp = TempDir::new()?;
    let log = unique_log(&tmp, "extract-docs-direct");

    let json_path = tmp.path().join("test.json");
    fs::write(&json_path, create_json_with_single_line_doc())?;

    let krate = match parse_rustdoc_json(&json_path) {
        Ok(k) => k,
        Err(e) => {
            append_to_log(&log, &format!("Parse error: {e}"))?;
            panic_with_log("Failed to parse fixture JSON", &log);
        }
    };

    // Find the test item directly in the index
    let test_item = krate
        .index
        .values()
        .find(|item| item.name.as_deref() == Some("simple_test"))
        .expect("Should find simple_test item");

    // Call extract_docs directly
    let docs = extract_docs(test_item);

    assert_eq!(
        docs.summary,
        Some("This is a simple test.".to_string()),
        "Direct extract_docs should work"
    );

    append_to_log(&log, "Direct extract_docs call successful")?;

    Ok(())
}

// =============================================================================
// Test: DocComment equality
// =============================================================================

/// Test that DocComment implements PartialEq correctly.
#[test]
fn test_doc_comment_equality() {
    use cargo_test_catalog::directives::ParsedDirectives;

    let doc1 = DocComment {
        summary: Some("Summary".to_string()),
        details_markdown: Some("Details".to_string()),
        raw: Some("Raw".to_string()),
        directives: ParsedDirectives::default(),
    };

    let doc2 = DocComment {
        summary: Some("Summary".to_string()),
        details_markdown: Some("Details".to_string()),
        raw: Some("Raw".to_string()),
        directives: ParsedDirectives::default(),
    };

    let doc3 = DocComment {
        summary: Some("Different".to_string()),
        details_markdown: Some("Details".to_string()),
        raw: Some("Raw".to_string()),
        directives: ParsedDirectives::default(),
    };

    assert_eq!(doc1, doc2, "Equal DocComments should be equal");
    assert_ne!(doc1, doc3, "Different DocComments should not be equal");
}

// =============================================================================
// Test: DocComment default
// =============================================================================

/// Test that DocComment::default() returns all None values and empty directives.
#[test]
fn test_doc_comment_default_values() {
    let doc = DocComment::default();

    assert!(doc.summary.is_none(), "Default summary should be None");
    assert!(
        doc.details_markdown.is_none(),
        "Default details should be None"
    );
    assert!(doc.raw.is_none(), "Default raw should be None");
    assert!(
        doc.directives.tags.is_empty(),
        "Default directives should have no tags"
    );
    assert!(
        doc.directives.owner.is_none(),
        "Default directives should have no owner"
    );
    assert!(
        doc.directives.ticket.is_none(),
        "Default directives should have no ticket"
    );
    assert!(
        doc.directives.timeout.is_none(),
        "Default directives should have no timeout"
    );
}
