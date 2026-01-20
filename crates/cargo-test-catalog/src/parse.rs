// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! JSON parsing module for rustdoc output.
//!
//! This module provides functionality to discover and parse rustdoc JSON files generated
//! by `cargo rustdoc --output-format json`. The parsed output uses the `rustdoc_types::Crate`
//! structure which contains all items (functions, modules, structs, etc.) documented in the crate.
//!
//! # Key Types
//!
//! - [`rustdoc_types::Crate`] - The root structure containing all documented items
//! - [`rustdoc_types::Item`] - A documented item (function, module, struct, etc.)
//! - [`rustdoc_types::ItemEnum`] - Discriminates different item kinds
//! - [`rustdoc_types::Id`] - Opaque identifier for items
//!
//! # Usage
//!
//! ```no_run
//! use std::path::Path;
//! use cargo_test_catalog::parse::{discover_json_files, parse_all_workspace_json};
//!
//! // Discover JSON files in the workspace
//! let workspace = Path::new("/path/to/workspace");
//! let json_files = discover_json_files(workspace)?;
//!
//! // Parse all JSON files
//! let parsed = parse_all_workspace_json(workspace)?;
//! for crate_info in &parsed {
//!     println!("Parsed {} with {} items",
//!         crate_info.path.display(),
//!         crate_info.krate.index.len()
//!     );
//! }
//! # Ok::<(), anyhow::Error>(())
//! ```
//!
//! # References
//!
//! - [rustdoc-types crate](https://docs.rs/rustdoc-types)
//! - [Rustdoc JSON RFC](https://rust-lang.github.io/rfcs/2963-rustdoc-json.html)

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use rustdoc_types::{Crate, Id, Item};
use thiserror::Error;

/// The minimum rustdoc JSON format version that this parser is known to support.
///
/// Format versions are not stable and may change with Rust releases. This constant
/// represents the minimum version tested with this crate. Versions older than this
/// may have incompatible schema changes.
///
/// See: https://github.com/rust-lang/rustdoc-types/blob/main/CHANGELOG.md
pub const MIN_SUPPORTED_FORMAT_VERSION: u32 = 30;

/// The maximum rustdoc JSON format version that this parser is known to support.
///
/// This represents the latest version tested with this crate. Newer versions may
/// have additional fields which should be handled gracefully by serde's default
/// behavior (ignoring unknown fields).
pub const MAX_SUPPORTED_FORMAT_VERSION: u32 = 56;

/// Errors that can occur when parsing rustdoc JSON files.
#[derive(Error, Debug)]
pub enum ParseError {
    /// The JSON file could not be read from disk.
    #[error("Failed to read file {path}: {source}")]
    IoError {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    /// The JSON content could not be parsed as valid JSON.
    #[error("Failed to parse JSON in {path}: {source}")]
    JsonError {
        path: PathBuf,
        #[source]
        source: serde_json::Error,
    },

    /// The JSON schema version is not supported.
    ///
    /// This error indicates that the format_version in the JSON file is outside
    /// the known supported range. The parsing may still succeed, but results
    /// may be incomplete or incorrect.
    #[error(
        "Unsupported rustdoc JSON format version {version} in {path}. \
        Supported range: {MIN_SUPPORTED_FORMAT_VERSION}-{MAX_SUPPORTED_FORMAT_VERSION}"
    )]
    UnsupportedFormatVersion { path: PathBuf, version: u32 },
}

/// A successfully parsed crate from a rustdoc JSON file.
///
/// This struct bundles the parsed `Crate` structure with metadata about the
/// source file, which can be useful for error reporting and multi-crate handling.
#[derive(Debug)]
pub struct ParsedCrate {
    /// The path to the source JSON file.
    pub path: PathBuf,

    /// The parsed crate structure containing all documented items.
    ///
    /// The `Crate` structure provides:
    /// - `root`: The [`Id`] of the root module
    /// - `crate_version`: Optional version string
    /// - `includes_private`: Whether private items are documented
    /// - `index`: A `HashMap<Id, Item>` of all documented items
    /// - `paths`: A `HashMap<Id, ItemSummary>` for path lookups
    /// - `format_version`: The JSON schema version
    ///
    /// See: https://docs.rs/rustdoc-types/latest/rustdoc_types/struct.Crate.html
    pub krate: Crate,
}

/// Discover all rustdoc JSON files in a workspace's target/doc directory.
///
/// After running `cargo rustdoc --output-format json`, the JSON files are placed
/// in `target/doc/<crate_name>.json`. This function scans that directory and
/// returns paths to all JSON files found.
///
/// # Arguments
///
/// * `workspace_path` - The path to the workspace root (containing Cargo.toml).
///
/// # Returns
///
/// A vector of paths to JSON files, sorted alphabetically. Returns an empty
/// vector if the target/doc directory doesn't exist.
///
/// # Errors
///
/// Returns an error if the target/doc directory exists but cannot be read.
///
/// # Example
///
/// ```no_run
/// use std::path::Path;
/// use cargo_test_catalog::parse::discover_json_files;
///
/// let workspace = Path::new("/path/to/workspace");
/// let json_files = discover_json_files(workspace)?;
///
/// for file in &json_files {
///     println!("Found: {}", file.display());
/// }
/// # Ok::<(), anyhow::Error>(())
/// ```
pub fn discover_json_files(workspace_path: &Path) -> Result<Vec<PathBuf>> {
    let doc_dir = workspace_path.join("target").join("doc");

    if !doc_dir.exists() {
        return Ok(Vec::new());
    }

    let mut json_files = Vec::new();

    let entries = fs::read_dir(&doc_dir)
        .with_context(|| format!("Failed to read target/doc directory: {}", doc_dir.display()))?;

    for entry in entries {
        let entry = entry.context("Failed to read directory entry")?;
        let path = entry.path();

        // Check if it's a .json file (not a directory)
        if path.is_file() {
            if let Some(ext) = path.extension() {
                if ext == "json" {
                    json_files.push(path);
                }
            }
        }
    }

    // Sort for consistent, deterministic output
    json_files.sort();

    Ok(json_files)
}

/// Parse a rustdoc JSON file into a `Crate` structure.
///
/// This function reads the specified JSON file and deserializes it into the
/// `rustdoc_types::Crate` structure. It validates the format version and warns
/// (but doesn't fail) if the version is outside the known supported range.
///
/// # Arguments
///
/// * `path` - The path to the rustdoc JSON file.
///
/// # Returns
///
/// The parsed `Crate` structure on success.
///
/// # Errors
///
/// Returns an error if:
/// - The file cannot be read
/// - The JSON content is malformed
/// - Required fields are missing from the JSON structure
///
/// Note: Format version mismatches produce a warning but do not cause an error,
/// as the schema is generally forward-compatible for basic operations.
///
/// # Example
///
/// ```no_run
/// use std::path::Path;
/// use cargo_test_catalog::parse::parse_rustdoc_json;
///
/// let json_path = Path::new("target/doc/my_crate.json");
/// let krate = parse_rustdoc_json(json_path)?;
///
/// println!("Crate version: {:?}", krate.crate_version);
/// println!("Number of items: {}", krate.index.len());
/// # Ok::<(), anyhow::Error>(())
/// ```
pub fn parse_rustdoc_json(path: &Path) -> Result<Crate> {
    // Read the file content
    let content = fs::read_to_string(path).map_err(|e| ParseError::IoError {
        path: path.to_path_buf(),
        source: e,
    })?;

    // Parse the JSON content into the Crate structure
    let krate: Crate = serde_json::from_str(&content).map_err(|e| ParseError::JsonError {
        path: path.to_path_buf(),
        source: e,
    })?;

    // Check format version and warn if outside known range
    // We don't fail on version mismatches because:
    // 1. Newer versions typically add fields (which serde ignores by default)
    // 2. We want to be resilient to minor schema changes
    if krate.format_version < MIN_SUPPORTED_FORMAT_VERSION
        || krate.format_version > MAX_SUPPORTED_FORMAT_VERSION
    {
        // Log a warning but continue - the parsing may still be correct
        // for the fields we care about
        eprintln!(
            "Warning: Rustdoc JSON format version {} in {} is outside \
            the known supported range ({}-{}). Some features may not work correctly.",
            krate.format_version,
            path.display(),
            MIN_SUPPORTED_FORMAT_VERSION,
            MAX_SUPPORTED_FORMAT_VERSION
        );
    }

    Ok(krate)
}

/// Iterate over all items in a crate's index.
///
/// This function provides an iterator over all documented items in the crate.
/// Items include modules, functions, structs, enums, traits, and other Rust
/// language constructs.
///
/// # Arguments
///
/// * `krate` - A reference to the parsed `Crate` structure.
///
/// # Returns
///
/// An iterator yielding `(&Id, &Item)` pairs for each item in the crate's index.
///
/// # Example
///
/// ```no_run
/// use cargo_test_catalog::parse::{parse_rustdoc_json, iter_all_items};
/// use rustdoc_types::ItemEnum;
/// use std::path::Path;
///
/// let krate = parse_rustdoc_json(Path::new("target/doc/my_crate.json"))?;
///
/// // Count functions in the crate
/// let function_count = iter_all_items(&krate)
///     .filter(|(_, item)| matches!(&item.inner, ItemEnum::Function(_)))
///     .count();
///
/// println!("Found {} functions", function_count);
/// # Ok::<(), anyhow::Error>(())
/// ```
///
/// # Notes
///
/// The iterator includes all items in the index, including those from
/// re-exported items and items with `#[doc(hidden)]`. Use the `Item` struct's
/// fields to filter as needed:
///
/// - `item.name` - The item's name (None for anonymous items)
/// - `item.attrs` - Attributes like `#[test]`, `#[ignore]`, etc.
/// - `item.visibility` - Public/private visibility
/// - `item.docs` - Documentation string
/// - `item.inner` - The `ItemEnum` variant with type-specific data
pub fn iter_all_items(krate: &Crate) -> impl Iterator<Item = (&Id, &Item)> {
    krate.index.iter()
}

/// Parse all rustdoc JSON files in a workspace.
///
/// This function discovers all JSON files in the workspace's `target/doc`
/// directory and parses each one into a `ParsedCrate` structure. This is
/// the primary entry point for bulk-processing a workspace's documentation.
///
/// # Arguments
///
/// * `workspace_path` - The path to the workspace root (containing Cargo.toml).
///
/// # Returns
///
/// A vector of `ParsedCrate` structures, one for each successfully parsed
/// JSON file. The vector is empty if no JSON files are found.
///
/// # Errors
///
/// Returns an error if any of the following occur:
/// - The target/doc directory cannot be read
/// - Any JSON file cannot be parsed
///
/// If you need to handle partial failures (parse some files even if others fail),
/// use `discover_json_files` and `parse_rustdoc_json` separately with appropriate
/// error handling.
///
/// # Example
///
/// ```no_run
/// use std::path::Path;
/// use cargo_test_catalog::parse::parse_all_workspace_json;
///
/// let workspace = Path::new("/path/to/workspace");
/// let parsed_crates = parse_all_workspace_json(workspace)?;
///
/// for pc in &parsed_crates {
///     println!(
///         "Crate from {}: {} items, format version {}",
///         pc.path.display(),
///         pc.krate.index.len(),
///         pc.krate.format_version
///     );
/// }
/// # Ok::<(), anyhow::Error>(())
/// ```
pub fn parse_all_workspace_json(workspace_path: &Path) -> Result<Vec<ParsedCrate>> {
    let json_files = discover_json_files(workspace_path)?;

    if json_files.is_empty() {
        return Ok(Vec::new());
    }

    let mut parsed_crates = Vec::with_capacity(json_files.len());

    for path in json_files {
        let krate = parse_rustdoc_json(&path)
            .with_context(|| format!("Failed to parse rustdoc JSON from {}", path.display()))?;

        parsed_crates.push(ParsedCrate { path, krate });
    }

    Ok(parsed_crates)
}

/// Check if an item has a specific attribute.
///
/// This is a utility function to check for attributes like `#[test]`, `#[ignore]`,
/// `#[should_panic]`, etc. in an item's attribute list.
///
/// # Arguments
///
/// * `item` - The item to check.
/// * `attr_name` - The attribute name to search for (e.g., "test", "ignore").
///
/// # Returns
///
/// `true` if the item has an attribute containing the specified name.
///
/// # Example
///
/// ```no_run
/// use cargo_test_catalog::parse::{parse_rustdoc_json, iter_all_items, has_attribute};
/// use rustdoc_types::ItemEnum;
/// use std::path::Path;
///
/// let krate = parse_rustdoc_json(Path::new("target/doc/my_crate.json"))?;
///
/// // Find all test functions
/// let tests: Vec<_> = iter_all_items(&krate)
///     .filter(|(_, item)| {
///         matches!(&item.inner, ItemEnum::Function(_)) && has_attribute(item, "test")
///     })
///     .collect();
///
/// for (id, item) in &tests {
///     println!("Test: {:?}", item.name);
/// }
/// # Ok::<(), anyhow::Error>(())
/// ```
///
/// # Notes
///
/// The attribute check is done using string containment, so searching for "test"
/// will match both `#[test]` and `#[tokio::test]`. For precise matching, inspect
/// the attrs directly.
///
/// # Implementation Details
///
/// Attributes like `#[test]`, `#[ignore]`, `#[should_panic]` are represented in
/// rustdoc JSON as `Attribute::Other(String)`, where the string contains the
/// pretty-printed attribute form (e.g., `"#[test]"`).
pub fn has_attribute(item: &Item, attr_name: &str) -> bool {
    use rustdoc_types::Attribute;

    item.attrs.iter().any(|attr| {
        match attr {
            // Most test-related attributes come through as Other(String)
            Attribute::Other(s) => s.contains(attr_name),
            // Handle specific known attribute variants
            Attribute::MustUse { .. } => attr_name == "must_use",
            Attribute::NonExhaustive => attr_name == "non_exhaustive",
            Attribute::MacroExport => attr_name == "macro_export",
            Attribute::NoMangle => attr_name == "no_mangle",
            Attribute::AutomaticallyDerived => attr_name == "automatically_derived",
            Attribute::ExportName(_) => attr_name == "export_name",
            Attribute::LinkSection(_) => attr_name == "link_section",
            Attribute::Repr(_) => attr_name == "repr",
            Attribute::TargetFeature { .. } => attr_name == "target_feature",
        }
    })
}

/// Validate that a JSON file is a valid rustdoc JSON file.
///
/// This function performs a quick validation of a JSON file without fully parsing
/// it. It checks:
/// 1. The file can be read
/// 2. The content is valid JSON
/// 3. The JSON has a `format_version` field (indicating it's rustdoc JSON)
///
/// This is useful for quickly filtering out non-rustdoc JSON files that may
/// exist in the target/doc directory.
///
/// # Arguments
///
/// * `path` - The path to the JSON file to validate.
///
/// # Returns
///
/// - `Ok(Some(version))` if the file is valid rustdoc JSON with the given format version
/// - `Ok(None)` if the file is valid JSON but not rustdoc JSON (no format_version)
/// - `Err(_)` if the file cannot be read or is not valid JSON
///
/// # Example
///
/// ```no_run
/// use std::path::Path;
/// use cargo_test_catalog::parse::validate_rustdoc_json;
///
/// match validate_rustdoc_json(Path::new("file.json"))? {
///     Some(version) => println!("Valid rustdoc JSON, format version {}", version),
///     None => println!("Not a rustdoc JSON file"),
/// }
/// # Ok::<(), anyhow::Error>(())
/// ```
pub fn validate_rustdoc_json(path: &Path) -> Result<Option<u32>> {
    let content = fs::read_to_string(path).map_err(|e| ParseError::IoError {
        path: path.to_path_buf(),
        source: e,
    })?;

    // Parse as generic JSON value to check for format_version
    let json: serde_json::Value =
        serde_json::from_str(&content).map_err(|e| ParseError::JsonError {
            path: path.to_path_buf(),
            source: e,
        })?;

    // Check if it has a format_version field (indicating rustdoc JSON)
    if let Some(version) = json.get("format_version").and_then(|v| v.as_u64()) {
        Ok(Some(version as u32))
    } else {
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::TempDir;

    /// Create a minimal valid rustdoc JSON structure.
    ///
    /// This creates a JSON string that matches the rustdoc_types::Crate schema
    /// with the minimum required fields.
    ///
    /// Note: The rustdoc-types schema has changed over time. Key fields:
    /// - `root`: An Id (u32) pointing to the root module
    /// - `index`: Maps Id (as string keys) to Item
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

    /// Create a rustdoc JSON structure with a test function item.
    ///
    /// Note: The `attrs` field uses the `Attribute` enum from rustdoc-types,
    /// which serializes as `{"other": "#[test]"}` for unknown attributes.
    /// The Id type is a u32, so we use integers for IDs.
    fn create_rustdoc_json_with_test_function() -> String {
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
                            "items": [1],
                            "is_stripped": false
                        }
                    }
                },
                "1": {
                    "id": 1,
                    "crate_id": 0,
                    "name": "test_something",
                    "span": null,
                    "visibility": "default",
                    "docs": "Test documentation",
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
                "0": {
                    "crate_id": 0,
                    "path": ["test_crate"],
                    "kind": "module"
                },
                "1": {
                    "crate_id": 0,
                    "path": ["test_crate", "test_something"],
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

    /// Verifies discover returns empty when no target/doc exists.
    #[test]
    fn test_discover_json_files_empty_dir() -> Result<()> {
        let tmp = TempDir::new()?;

        // No target/doc directory exists
        let files = discover_json_files(tmp.path())?;
        assert!(
            files.is_empty(),
            "Should return empty vec when no target/doc exists"
        );

        Ok(())
    }

    /// Verifies discover finds JSON files and ignores non-JSON.
    #[test]
    fn test_discover_json_files_with_json_files() -> Result<()> {
        let tmp = TempDir::new()?;
        let doc_dir = tmp.path().join("target").join("doc");
        fs::create_dir_all(&doc_dir)?;

        // Create some JSON files
        fs::write(doc_dir.join("crate_a.json"), "{}")?;
        fs::write(doc_dir.join("crate_b.json"), "{}")?;

        // Create a non-JSON file that should be ignored
        fs::write(doc_dir.join("index.html"), "<html></html>")?;

        let files = discover_json_files(tmp.path())?;

        assert_eq!(files.len(), 2, "Should find exactly 2 JSON files");
        assert!(
            files[0].ends_with("crate_a.json"),
            "First file should be crate_a.json"
        );
        assert!(
            files[1].ends_with("crate_b.json"),
            "Second file should be crate_b.json"
        );

        Ok(())
    }

    /// Verifies minimal rustdoc JSON parses correctly.
    #[test]
    fn test_parse_rustdoc_json_minimal() -> Result<()> {
        let tmp = TempDir::new()?;
        let json_path = tmp.path().join("test.json");

        // Use a format version within supported range
        let json_content = create_minimal_rustdoc_json(36);
        fs::write(&json_path, &json_content)?;

        let krate = parse_rustdoc_json(&json_path)?;

        assert_eq!(krate.crate_version.as_deref(), Some("0.1.0"));
        assert!(krate.includes_private);
        assert_eq!(krate.format_version, 36);
        assert!(
            krate.index.is_empty(),
            "Minimal JSON should have empty index"
        );

        Ok(())
    }

    /// Verifies rustdoc JSON with test functions parses items.
    #[test]
    fn test_parse_rustdoc_json_with_items() -> Result<()> {
        let tmp = TempDir::new()?;
        let json_path = tmp.path().join("test.json");

        let json_content = create_rustdoc_json_with_test_function();
        fs::write(&json_path, &json_content)?;

        let krate = parse_rustdoc_json(&json_path)?;

        assert_eq!(
            krate.index.len(),
            2,
            "Should have 2 items (module + function)"
        );

        // Verify we can iterate items
        let items: Vec<_> = iter_all_items(&krate).collect();
        assert_eq!(items.len(), 2);

        // Check for the test function
        let test_fn = items.iter().find(|(_, item)| item.name.as_deref() == Some("test_something"));
        assert!(test_fn.is_some(), "Should find test_something function");

        let (_, test_item) = test_fn.unwrap();
        assert!(
            has_attribute(test_item, "test"),
            "test_something should have #[test] attribute"
        );

        Ok(())
    }

    /// Verifies invalid JSON returns parse error.
    #[test]
    fn test_parse_rustdoc_json_invalid_json() {
        let tmp = TempDir::new().unwrap();
        let json_path = tmp.path().join("invalid.json");

        // Write invalid JSON
        fs::write(&json_path, "{ this is not valid json }").unwrap();

        let result = parse_rustdoc_json(&json_path);
        assert!(result.is_err(), "Should fail on invalid JSON");

        let err = result.unwrap_err();
        let err_string = err.to_string();
        assert!(err_string.contains("parse JSON") || err_string.contains("JSON"));
    }

    /// Verifies incomplete rustdoc JSON fails parsing.
    #[test]
    fn test_parse_rustdoc_json_missing_fields() {
        let tmp = TempDir::new().unwrap();
        let json_path = tmp.path().join("incomplete.json");

        // Write valid JSON but missing required rustdoc fields
        fs::write(&json_path, r#"{"foo": "bar"}"#).unwrap();

        let result = parse_rustdoc_json(&json_path);
        assert!(result.is_err(), "Should fail on incomplete rustdoc JSON");
    }

    /// Verifies nonexistent file returns read error.
    #[test]
    fn test_parse_rustdoc_json_nonexistent_file() {
        let result = parse_rustdoc_json(Path::new("/nonexistent/path/to/file.json"));
        assert!(result.is_err(), "Should fail on nonexistent file");

        let err = result.unwrap_err();
        let err_string = err.to_string();
        assert!(err_string.contains("read file") || err_string.contains("Failed"));
    }

    /// Verifies parse_all_workspace_json parses multiple crates.
    #[test]
    fn test_parse_all_workspace_json() -> Result<()> {
        let tmp = TempDir::new()?;
        let doc_dir = tmp.path().join("target").join("doc");
        fs::create_dir_all(&doc_dir)?;

        // Create multiple valid rustdoc JSON files
        fs::write(
            doc_dir.join("crate_a.json"),
            create_minimal_rustdoc_json(36),
        )?;
        fs::write(
            doc_dir.join("crate_b.json"),
            create_minimal_rustdoc_json(36),
        )?;

        let parsed = parse_all_workspace_json(tmp.path())?;

        assert_eq!(parsed.len(), 2, "Should parse 2 crates");
        assert!(parsed[0].path.ends_with("crate_a.json"));
        assert!(parsed[1].path.ends_with("crate_b.json"));

        Ok(())
    }

    /// Verifies empty workspace returns empty crate list.
    #[test]
    fn test_parse_all_workspace_json_empty() -> Result<()> {
        let tmp = TempDir::new()?;

        let parsed = parse_all_workspace_json(tmp.path())?;
        assert!(
            parsed.is_empty(),
            "Should return empty vec when no JSON files exist"
        );

        Ok(())
    }

    /// Verifies valid rustdoc JSON returns format version.
    #[test]
    fn test_validate_rustdoc_json_valid() -> Result<()> {
        let tmp = TempDir::new()?;
        let json_path = tmp.path().join("valid.json");

        fs::write(&json_path, create_minimal_rustdoc_json(42))?;

        let result = validate_rustdoc_json(&json_path)?;
        assert_eq!(result, Some(42), "Should return format version 42");

        Ok(())
    }

    /// Verifies non-rustdoc JSON returns None.
    #[test]
    fn test_validate_rustdoc_json_not_rustdoc() -> Result<()> {
        let tmp = TempDir::new()?;
        let json_path = tmp.path().join("other.json");

        // Valid JSON but not rustdoc JSON (no format_version)
        fs::write(&json_path, r#"{"foo": "bar"}"#)?;

        let result = validate_rustdoc_json(&json_path)?;
        assert_eq!(result, None, "Should return None for non-rustdoc JSON");

        Ok(())
    }

    /// Verifies has_attribute detects test attribute presence.
    #[test]
    fn test_has_attribute() {
        // Create a mock item with test attribute
        // We'll use the full JSON parse approach to get a real Item
        let tmp = TempDir::new().unwrap();
        let json_path = tmp.path().join("test.json");
        fs::write(&json_path, create_rustdoc_json_with_test_function()).unwrap();

        let krate = parse_rustdoc_json(&json_path).unwrap();

        // Find the test function
        let test_fn = iter_all_items(&krate)
            .find(|(_, item)| item.name.as_deref() == Some("test_something"))
            .map(|(_, item)| item)
            .unwrap();

        assert!(has_attribute(test_fn, "test"));
        assert!(!has_attribute(test_fn, "ignore"));
        assert!(!has_attribute(test_fn, "should_panic"));
    }

    /// Verifies iter_all_items returns all index items.
    #[test]
    fn test_iter_all_items_yields_correct_count() -> Result<()> {
        let tmp = TempDir::new()?;
        let json_path = tmp.path().join("test.json");
        fs::write(&json_path, create_rustdoc_json_with_test_function())?;

        let krate = parse_rustdoc_json(&json_path)?;
        let items: Vec<_> = iter_all_items(&krate).collect();

        assert_eq!(items.len(), 2, "Should have 2 items");
        assert_eq!(
            items.len(),
            krate.index.len(),
            "Iterator count should match index length"
        );

        Ok(())
    }
}
