// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration tests for the `test_discovery` module.
//!
//! These tests verify the test function identification and attribute extraction
//! functionality using fixture JSON files created in temporary directories.
//!
//! The tests use the rustdoc JSON format as documented in the rustdoc-types crate:
//! https://docs.rs/rustdoc-types
//!
//! # Test Structure
//!
//! Each test creates a fixture JSON file that simulates rustdoc output, then
//! uses the test_discovery module to identify and extract test information.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::Result;
use tempfile::TempDir;

use cargo_test_catalog::parse::parse_rustdoc_json;
use cargo_test_catalog::test_discovery::{
    TestMacroConfig, extract_test_attrs, find_all_tests, find_all_tests_with_config,
    is_test_function,
};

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

/// Create a minimal rustdoc JSON structure with no items.
fn create_minimal_rustdoc_json() -> String {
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
                        "items": [],
                        "is_stripped": false
                    }
                }
            }
        },
        "paths": {
            "0": {
                "crate_id": 0,
                "path": ["test_crate"],
                "kind": "module"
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

/// Create a rustdoc JSON with a basic test function.
///
/// This creates a structure with:
/// - A root module
/// - A function with `#[test]` attribute
fn create_json_with_basic_test() -> String {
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
                "name": "test_basic_functionality",
                "span": {
                    "filename": "src/lib.rs",
                    "begin": [10, 1],
                    "end": [15, 2]
                },
                "visibility": "default",
                "docs": "A basic test function",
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
            "1": { "crate_id": 0, "path": ["test_crate", "test_basic_functionality"], "kind": "function" }
        },
        "external_crates": {},
        "target": { "triple": "x86_64-unknown-linux-gnu", "target_features": [] },
        "format_version": 36
    })
    .to_string()
}

/// Create a rustdoc JSON with a test function that has both #[test] and #[ignore].
fn create_json_with_ignored_test() -> String {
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
                "name": "test_active",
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
                "name": "test_ignored_function",
                "span": null,
                "visibility": "default",
                "docs": null,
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
            }
        },
        "paths": {
            "0": { "crate_id": 0, "path": ["test_crate"], "kind": "module" },
            "1": { "crate_id": 0, "path": ["test_crate", "test_active"], "kind": "function" },
            "2": { "crate_id": 0, "path": ["test_crate", "test_ignored_function"], "kind": "function" }
        },
        "external_crates": {},
        "target": { "triple": "x86_64-unknown-linux-gnu", "target_features": [] },
        "format_version": 36
    })
    .to_string()
}

/// Create a rustdoc JSON with tests that have #[should_panic] attribute.
fn create_json_with_should_panic_tests() -> String {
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
                "name": "test_simple_panic",
                "span": null,
                "visibility": "default",
                "docs": null,
                "links": {},
                "attrs": [{"other": "#[test]"}, {"other": "#[should_panic]"}],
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
                "name": "test_panic_with_message",
                "span": null,
                "visibility": "default",
                "docs": null,
                "links": {},
                "attrs": [{"other": "#[test]"}, {"other": "#[should_panic(expected = \"error message\")]"}],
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
            "1": { "crate_id": 0, "path": ["test_crate", "test_simple_panic"], "kind": "function" },
            "2": { "crate_id": 0, "path": ["test_crate", "test_panic_with_message"], "kind": "function" }
        },
        "external_crates": {},
        "target": { "triple": "x86_64-unknown-linux-gnu", "target_features": [] },
        "format_version": 36
    })
    .to_string()
}

/// Create a rustdoc JSON with async test macros (tokio::test, rstest).
fn create_json_with_async_test_macros() -> String {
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
                        "items": [1, 2, 3, 4],
                        "is_stripped": false
                    }
                }
            },
            "1": {
                "id": 1,
                "crate_id": 0,
                "name": "test_standard",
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
                "name": "test_tokio_async",
                "span": null,
                "visibility": "default",
                "docs": null,
                "links": {},
                "attrs": [{"other": "#[tokio::test]"}],
                "deprecation": null,
                "inner": {
                    "function": {
                        "sig": { "inputs": [], "output": null, "is_c_variadic": false },
                        "generics": { "params": [], "where_predicates": [] },
                        "header": { "is_const": false, "is_unsafe": false, "is_async": true, "abi": "Rust" },
                        "has_body": true
                    }
                }
            },
            "3": {
                "id": 3,
                "crate_id": 0,
                "name": "test_rstest_parameterized",
                "span": null,
                "visibility": "default",
                "docs": null,
                "links": {},
                "attrs": [{"other": "#[rstest]"}],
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
            "4": {
                "id": 4,
                "crate_id": 0,
                "name": "test_tokio_with_config",
                "span": null,
                "visibility": "default",
                "docs": null,
                "links": {},
                "attrs": [{"other": "#[tokio::test(flavor = \"multi_thread\", worker_threads = 2)]"}],
                "deprecation": null,
                "inner": {
                    "function": {
                        "sig": { "inputs": [], "output": null, "is_c_variadic": false },
                        "generics": { "params": [], "where_predicates": [] },
                        "header": { "is_const": false, "is_unsafe": false, "is_async": true, "abi": "Rust" },
                        "has_body": true
                    }
                }
            }
        },
        "paths": {
            "0": { "crate_id": 0, "path": ["test_crate"], "kind": "module" },
            "1": { "crate_id": 0, "path": ["test_crate", "test_standard"], "kind": "function" },
            "2": { "crate_id": 0, "path": ["test_crate", "test_tokio_async"], "kind": "function" },
            "3": { "crate_id": 0, "path": ["test_crate", "test_rstest_parameterized"], "kind": "function" },
            "4": { "crate_id": 0, "path": ["test_crate", "test_tokio_with_config"], "kind": "function" }
        },
        "external_crates": {},
        "target": { "triple": "x86_64-unknown-linux-gnu", "target_features": [] },
        "format_version": 36
    })
    .to_string()
}

/// Create a rustdoc JSON with various attribute formatting variations.
fn create_json_with_attribute_variations() -> String {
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
                        "items": [1, 2, 3, 4],
                        "is_stripped": false
                    }
                }
            },
            "1": {
                "id": 1,
                "crate_id": 0,
                "name": "test_no_space",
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
                "name": "test_with_spaces",
                "span": null,
                "visibility": "default",
                "docs": null,
                "links": {},
                "attrs": [{"other": "#[ test ]"}],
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
                "name": "test_ignore_with_reason",
                "span": null,
                "visibility": "default",
                "docs": null,
                "links": {},
                "attrs": [{"other": "#[test]"}, {"other": "#[ignore = \"not yet implemented\"]"}],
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
            "4": {
                "id": 4,
                "crate_id": 0,
                "name": "not_a_test_helper",
                "span": null,
                "visibility": "default",
                "docs": null,
                "links": {},
                "attrs": [],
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
            "1": { "crate_id": 0, "path": ["test_crate", "test_no_space"], "kind": "function" },
            "2": { "crate_id": 0, "path": ["test_crate", "test_with_spaces"], "kind": "function" },
            "3": { "crate_id": 0, "path": ["test_crate", "test_ignore_with_reason"], "kind": "function" },
            "4": { "crate_id": 0, "path": ["test_crate", "not_a_test_helper"], "kind": "function" }
        },
        "external_crates": {},
        "target": { "triple": "x86_64-unknown-linux-gnu", "target_features": [] },
        "format_version": 36
    })
    .to_string()
}

/// Create a rustdoc JSON with nested modules.
fn create_json_with_nested_modules() -> String {
    serde_json::json!({
        "root": 0,
        "crate_version": "0.1.0",
        "includes_private": true,
        "index": {
            "0": {
                "id": 0,
                "crate_id": 0,
                "name": "my_crate",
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
                "name": "submodule",
                "span": null,
                "visibility": "public",
                "docs": null,
                "links": {},
                "attrs": [],
                "deprecation": null,
                "inner": {
                    "module": {
                        "is_crate": false,
                        "items": [2],
                        "is_stripped": false
                    }
                }
            },
            "2": {
                "id": 2,
                "crate_id": 0,
                "name": "test_in_submodule",
                "span": {
                    "filename": "src/submodule.rs",
                    "begin": [5, 1],
                    "end": [10, 2]
                },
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
            }
        },
        "paths": {
            "0": { "crate_id": 0, "path": ["my_crate"], "kind": "module" },
            "1": { "crate_id": 0, "path": ["my_crate", "submodule"], "kind": "module" },
            "2": { "crate_id": 0, "path": ["my_crate", "submodule", "test_in_submodule"], "kind": "function" }
        },
        "external_crates": {},
        "target": { "triple": "x86_64-unknown-linux-gnu", "target_features": [] },
        "format_version": 36
    })
    .to_string()
}

// =============================================================================
// Test: Identifies basic test attribute
// =============================================================================

/// Test that a function with `#[test]` attribute is correctly identified as a test.
///
/// This verifies:
/// - is_test_function returns true for a function with #[test]
/// - extract_test_attrs correctly extracts the test macro name
/// - find_all_tests includes the test in its results
#[test]
fn test_identifies_basic_test_attribute() -> Result<()> {
    let tmp = TempDir::new()?;
    let log = unique_log(&tmp, "basic-test-attr");

    append_to_log(&log, "Creating fixture with basic #[test] attribute...")?;

    let json_path = tmp.path().join("basic_test.json");
    fs::write(&json_path, create_json_with_basic_test())?;

    let krate = match parse_rustdoc_json(&json_path) {
        Ok(k) => k,
        Err(e) => {
            append_to_log(&log, &format!("Parse error: {e}"))?;
            panic_with_log("Failed to parse fixture JSON", &log);
        }
    };

    append_to_log(&log, "Parsed JSON successfully")?;

    // Find the test function item
    let test_item = krate
        .index
        .values()
        .find(|item| item.name.as_deref() == Some("test_basic_functionality"))
        .expect("Should find test_basic_functionality");

    // Verify is_test_function returns true
    assert!(
        is_test_function(test_item),
        "is_test_function should return true for function with #[test]"
    );
    append_to_log(&log, "is_test_function returned true")?;

    // Verify extract_test_attrs extracts correct info
    let attrs = extract_test_attrs(test_item);
    assert!(attrs.is_test, "attrs.is_test should be true");
    assert_eq!(attrs.test_macro, "test", "test_macro should be 'test'");
    assert!(!attrs.is_ignored, "should not be ignored");
    assert!(!attrs.should_panic, "should not should_panic");
    append_to_log(&log, "extract_test_attrs returned correct values")?;

    // Verify find_all_tests includes the test
    let tests = find_all_tests(&krate);
    assert_eq!(tests.len(), 1, "Should find exactly 1 test");
    assert_eq!(tests[0].name, "test_basic_functionality");
    assert_eq!(tests[0].path, "test_crate::test_basic_functionality");
    append_to_log(&log, "find_all_tests found the test")?;

    // Verify source location is extracted
    assert!(
        tests[0].source.is_some(),
        "Source location should be present"
    );
    let source = tests[0].source.as_ref().unwrap();
    assert_eq!(source.file, PathBuf::from("src/lib.rs"));
    assert_eq!(source.line, 10);
    append_to_log(&log, "Source location extracted correctly")?;

    Ok(())
}

// =============================================================================
// Test: Identifies ignored tests
// =============================================================================

/// Test that functions with both `#[test]` and `#[ignore]` are correctly identified.
///
/// This verifies:
/// - Both test functions are found
/// - The ignored test has is_ignored = true
/// - The active test has is_ignored = false
#[test]
fn test_identifies_ignored_tests() -> Result<()> {
    let tmp = TempDir::new()?;
    let log = unique_log(&tmp, "ignored-tests");

    append_to_log(&log, "Creating fixture with ignored test...")?;

    let json_path = tmp.path().join("ignored_test.json");
    fs::write(&json_path, create_json_with_ignored_test())?;

    let krate = match parse_rustdoc_json(&json_path) {
        Ok(k) => k,
        Err(e) => {
            append_to_log(&log, &format!("Parse error: {e}"))?;
            panic_with_log("Failed to parse fixture JSON", &log);
        }
    };

    let tests = find_all_tests(&krate);
    assert_eq!(tests.len(), 2, "Should find 2 tests");

    // Find the active test
    let active_test =
        tests.iter().find(|t| t.name == "test_active").expect("Should find test_active");
    assert!(
        !active_test.attrs.is_ignored,
        "test_active should not be ignored"
    );
    append_to_log(&log, "Active test correctly identified as not ignored")?;

    // Find the ignored test
    let ignored_test = tests
        .iter()
        .find(|t| t.name == "test_ignored_function")
        .expect("Should find test_ignored_function");
    assert!(
        ignored_test.attrs.is_ignored,
        "test_ignored_function should be ignored"
    );
    assert!(
        ignored_test.attrs.is_test,
        "test_ignored_function should still be a test"
    );
    append_to_log(&log, "Ignored test correctly identified")?;

    Ok(())
}

// =============================================================================
// Test: Identifies should_panic tests
// =============================================================================

/// Test that functions with `#[should_panic]` attribute are correctly identified.
///
/// This verifies:
/// - Simple `#[should_panic]` is detected
/// - `#[should_panic(expected = "...")]` with message is also detected
#[test]
fn test_identifies_should_panic_tests() -> Result<()> {
    let tmp = TempDir::new()?;
    let log = unique_log(&tmp, "should-panic-tests");

    append_to_log(&log, "Creating fixture with should_panic tests...")?;

    let json_path = tmp.path().join("should_panic_test.json");
    fs::write(&json_path, create_json_with_should_panic_tests())?;

    let krate = match parse_rustdoc_json(&json_path) {
        Ok(k) => k,
        Err(e) => {
            append_to_log(&log, &format!("Parse error: {e}"))?;
            panic_with_log("Failed to parse fixture JSON", &log);
        }
    };

    let tests = find_all_tests(&krate);
    assert_eq!(tests.len(), 2, "Should find 2 tests");

    // Check simple should_panic
    let simple_panic = tests
        .iter()
        .find(|t| t.name == "test_simple_panic")
        .expect("Should find test_simple_panic");
    assert!(
        simple_panic.attrs.should_panic,
        "test_simple_panic should have should_panic"
    );
    assert!(
        simple_panic.attrs.is_test,
        "should still be identified as a test"
    );
    append_to_log(&log, "Simple should_panic detected")?;

    // Check should_panic with expected message
    let panic_with_msg = tests
        .iter()
        .find(|t| t.name == "test_panic_with_message")
        .expect("Should find test_panic_with_message");
    assert!(
        panic_with_msg.attrs.should_panic,
        "test_panic_with_message should have should_panic"
    );
    append_to_log(&log, "should_panic with expected message detected")?;

    Ok(())
}

// =============================================================================
// Test: Identifies async test macros
// =============================================================================

/// Test that async test macros like `#[tokio::test]` and `#[rstest]` are identified.
///
/// This verifies:
/// - Standard #[test] is detected
/// - #[tokio::test] is detected with correct macro name
/// - #[rstest] is detected
/// - #[tokio::test(flavor = "...")] with parameters is detected
#[test]
fn test_identifies_async_test_macros() -> Result<()> {
    let tmp = TempDir::new()?;
    let log = unique_log(&tmp, "async-test-macros");

    append_to_log(&log, "Creating fixture with async test macros...")?;

    let json_path = tmp.path().join("async_tests.json");
    fs::write(&json_path, create_json_with_async_test_macros())?;

    let krate = match parse_rustdoc_json(&json_path) {
        Ok(k) => k,
        Err(e) => {
            append_to_log(&log, &format!("Parse error: {e}"))?;
            panic_with_log("Failed to parse fixture JSON", &log);
        }
    };

    let tests = find_all_tests(&krate);
    assert_eq!(tests.len(), 4, "Should find 4 tests");

    // Check standard test
    let standard = tests
        .iter()
        .find(|t| t.name == "test_standard")
        .expect("Should find test_standard");
    assert_eq!(standard.attrs.test_macro, "test");
    append_to_log(&log, "Standard #[test] identified")?;

    // Check tokio::test
    let tokio_test = tests
        .iter()
        .find(|t| t.name == "test_tokio_async")
        .expect("Should find test_tokio_async");
    assert_eq!(tokio_test.attrs.test_macro, "tokio::test");
    append_to_log(&log, "#[tokio::test] identified")?;

    // Check rstest
    let rstest = tests
        .iter()
        .find(|t| t.name == "test_rstest_parameterized")
        .expect("Should find test_rstest_parameterized");
    assert_eq!(rstest.attrs.test_macro, "rstest");
    append_to_log(&log, "#[rstest] identified")?;

    // Check tokio::test with config
    let tokio_config = tests
        .iter()
        .find(|t| t.name == "test_tokio_with_config")
        .expect("Should find test_tokio_with_config");
    assert_eq!(tokio_config.attrs.test_macro, "tokio::test");
    append_to_log(&log, "#[tokio::test(...)] with config identified")?;

    Ok(())
}

// =============================================================================
// Test: Resilient to attribute formatting
// =============================================================================

/// Test that attribute detection handles various whitespace patterns.
///
/// This verifies:
/// - #[test] (no spaces) is detected
/// - #[ test ] (with spaces) is detected
/// - #[ignore = "reason"] with parameters is detected
/// - Functions without test attributes are not falsely identified
#[test]
fn test_resilient_to_attribute_formatting() -> Result<()> {
    let tmp = TempDir::new()?;
    let log = unique_log(&tmp, "attr-formatting");

    append_to_log(&log, "Creating fixture with attribute variations...")?;

    let json_path = tmp.path().join("attr_variations.json");
    fs::write(&json_path, create_json_with_attribute_variations())?;

    let krate = match parse_rustdoc_json(&json_path) {
        Ok(k) => k,
        Err(e) => {
            append_to_log(&log, &format!("Parse error: {e}"))?;
            panic_with_log("Failed to parse fixture JSON", &log);
        }
    };

    let tests = find_all_tests(&krate);

    // Should find 3 tests (not the helper function)
    assert_eq!(tests.len(), 3, "Should find 3 tests (not the helper)");

    // Verify the helper function is not included
    let helper = tests.iter().find(|t| t.name == "not_a_test_helper");
    assert!(
        helper.is_none(),
        "Helper function should not be identified as a test"
    );
    append_to_log(&log, "Helper function correctly excluded")?;

    // Verify #[test] without spaces
    let no_space = tests
        .iter()
        .find(|t| t.name == "test_no_space")
        .expect("Should find test_no_space");
    assert!(no_space.attrs.is_test);
    append_to_log(&log, "#[test] without spaces detected")?;

    // Verify #[ test ] with spaces
    let with_spaces = tests
        .iter()
        .find(|t| t.name == "test_with_spaces")
        .expect("Should find test_with_spaces");
    assert!(with_spaces.attrs.is_test);
    append_to_log(&log, "#[ test ] with spaces detected")?;

    // Verify #[ignore = "reason"]
    let ignore_reason = tests
        .iter()
        .find(|t| t.name == "test_ignore_with_reason")
        .expect("Should find test_ignore_with_reason");
    assert!(ignore_reason.attrs.is_ignored);
    append_to_log(&log, "#[ignore = \"reason\"] detected")?;

    Ok(())
}

// =============================================================================
// Test: Module path building
// =============================================================================

/// Test that module paths are correctly built for nested modules.
///
/// This verifies:
/// - Tests in nested modules have the correct full path
/// - The path can be used to run the test with cargo test
#[test]
fn test_builds_correct_module_path() -> Result<()> {
    let tmp = TempDir::new()?;
    let log = unique_log(&tmp, "module-path");

    append_to_log(&log, "Creating fixture with nested modules...")?;

    let json_path = tmp.path().join("nested_modules.json");
    fs::write(&json_path, create_json_with_nested_modules())?;

    let krate = match parse_rustdoc_json(&json_path) {
        Ok(k) => k,
        Err(e) => {
            append_to_log(&log, &format!("Parse error: {e}"))?;
            panic_with_log("Failed to parse fixture JSON", &log);
        }
    };

    let tests = find_all_tests(&krate);
    assert_eq!(tests.len(), 1, "Should find 1 test");

    let test = &tests[0];
    assert_eq!(test.name, "test_in_submodule");
    assert_eq!(
        test.path, "my_crate::submodule::test_in_submodule",
        "Path should include full module hierarchy"
    );
    append_to_log(&log, "Module path correctly built")?;

    // Verify source location for nested module
    let source = test.source.as_ref().expect("Should have source location");
    assert_eq!(source.file, PathBuf::from("src/submodule.rs"));
    assert_eq!(source.line, 5);
    append_to_log(&log, "Source location correct for nested module")?;

    Ok(())
}

// =============================================================================
// Test: Empty crate handling
// =============================================================================

/// Test that crates with no tests return an empty list.
#[test]
fn test_empty_crate_returns_no_tests() -> Result<()> {
    let tmp = TempDir::new()?;

    let json_path = tmp.path().join("empty.json");
    fs::write(&json_path, create_minimal_rustdoc_json())?;

    let krate = parse_rustdoc_json(&json_path)?;
    let tests = find_all_tests(&krate);

    assert!(tests.is_empty(), "Empty crate should have no tests");

    Ok(())
}

// =============================================================================
// Test: Custom macro configuration
// =============================================================================

/// Test that custom test macro configurations work correctly.
#[test]
fn test_custom_macro_configuration() -> Result<()> {
    let tmp = TempDir::new()?;
    let log = unique_log(&tmp, "custom-macro-config");

    // Create a fixture with a custom test macro
    let json = serde_json::json!({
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
                "name": "test_custom",
                "span": null,
                "visibility": "default",
                "docs": null,
                "links": {},
                "attrs": [{"other": "#[my_custom_test]"}],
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
            "1": { "crate_id": 0, "path": ["test_crate", "test_custom"], "kind": "function" }
        },
        "external_crates": {},
        "target": { "triple": "x86_64-unknown-linux-gnu", "target_features": [] },
        "format_version": 36
    })
    .to_string();

    let json_path = tmp.path().join("custom_macro.json");
    fs::write(&json_path, &json)?;

    let krate = parse_rustdoc_json(&json_path)?;

    // With default config, should not find the custom test
    let tests_default = find_all_tests(&krate);
    assert!(
        tests_default.is_empty(),
        "Default config should not recognize custom macro"
    );
    append_to_log(&log, "Default config correctly ignores custom macro")?;

    // With custom config, should find the test
    let mut config = TestMacroConfig::default();
    config.add_macro("my_custom_test");

    let tests_custom = find_all_tests_with_config(&krate, &config);
    assert_eq!(tests_custom.len(), 1, "Custom config should find the test");
    assert_eq!(tests_custom[0].attrs.test_macro, "my_custom_test");
    append_to_log(&log, "Custom config recognizes custom macro")?;

    Ok(())
}

// =============================================================================
// Test: Non-function items are ignored
// =============================================================================

/// Test that non-function items (structs, modules, etc.) are not identified as tests.
#[test]
fn test_non_function_items_ignored() -> Result<()> {
    let tmp = TempDir::new()?;

    // Create a fixture with a struct that has a test-like attribute
    // (this shouldn't happen in real code, but tests robustness)
    let json = serde_json::json!({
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
                "name": "TestStruct",
                "span": null,
                "visibility": "public",
                "docs": null,
                "links": {},
                "attrs": [{"other": "#[test]"}],  // Unusual but test robustness
                "deprecation": null,
                "inner": {
                    "struct": {
                        "kind": "unit",
                        "generics": { "params": [], "where_predicates": [] },
                        "impls": []
                    }
                }
            }
        },
        "paths": {
            "0": { "crate_id": 0, "path": ["test_crate"], "kind": "module" },
            "1": { "crate_id": 0, "path": ["test_crate", "TestStruct"], "kind": "struct" }
        },
        "external_crates": {},
        "target": { "triple": "x86_64-unknown-linux-gnu", "target_features": [] },
        "format_version": 36
    })
    .to_string();

    let json_path = tmp.path().join("non_function.json");
    fs::write(&json_path, &json)?;

    let krate = parse_rustdoc_json(&json_path)?;
    let tests = find_all_tests(&krate);

    assert!(
        tests.is_empty(),
        "Non-function items should not be identified as tests"
    );

    Ok(())
}
