// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Catalog data model for test metadata.
//!
//! This module defines the unified catalog data model that can be serialized to JSON.
//! The catalog contains all discovered tests with their metadata, including:
//!
//! - Stable unique identifiers for each test
//! - Package and target information
//! - Documentation (summary and full markdown)
//! - Classification tags and ownership metadata
//! - Test attributes (ignore, should_panic)
//! - Source location information
//!
//! # Catalog Structure
//!
//! The catalog has a hierarchical structure:
//!
//! ```text
//! Catalog
//! ├── version: Schema version for forward compatibility
//! ├── generated_at: ISO 8601 timestamp
//! ├── toolchain: Optional Rust toolchain information
//! └── entries: Vec<CatalogEntry>
//!     └── CatalogEntry
//!         ├── id: Stable unique identifier
//!         ├── package, target_kind, target_name, path
//!         ├── summary, details_markdown (documentation)
//!         ├── tags, owner, ticket, timeout (directives)
//!         ├── attrs: TestAttrs (ignore, should_panic)
//!         ├── source: Source location
//!         └── origin: Where the entry came from
//! ```
//!
//! # ID Format
//!
//! Test IDs follow the format: `{package}/{target_kind}:{target_name}::{path}`
//!
//! Examples:
//! - `my_crate/lib:my_crate::tests::test_foo`
//! - `my_crate/test:integration_tests::auth::test_login_success`
//! - `my_crate/bin:my_app::tests::test_cli`
//!
//! # Usage
//!
//! ```no_run
//! use cargo_test_catalog::catalog::{Catalog, CatalogEntry, Origin, ToolchainInfo};
//! use cargo_test_catalog::parse::parse_rustdoc_json;
//! use cargo_test_catalog::test_discovery::find_all_tests;
//! use std::path::Path;
//!
//! // Parse rustdoc JSON and find tests
//! let krate = parse_rustdoc_json(Path::new("target/doc/my_crate.json"))?;
//! let tests = find_all_tests(&krate);
//!
//! // Convert to catalog entries
//! let entries: Vec<CatalogEntry> = tests
//!     .into_iter()
//!     .map(|t| CatalogEntry::from_test_function(t, "my_crate", "lib", "my_crate"))
//!     .collect();
//!
//! // Create catalog
//! let catalog = Catalog::new_with_entries(entries, None);
//!
//! // Serialize to JSON
//! let json = serde_json::to_string_pretty(&catalog)?;
//! println!("{}", json);
//! # Ok::<(), anyhow::Error>(())
//! ```
//!
//! # Schema Version
//!
//! The current schema version is 1. Future versions may add new fields while
//! maintaining backward compatibility. Tools consuming the catalog should
//! check the version field and handle unknown fields gracefully.

use std::path::PathBuf;

use chrono::Utc;
use serde::{Deserialize, Serialize};

use crate::test_discovery::TestFunction;

/// Current schema version for the catalog format.
///
/// This version is incremented when breaking changes are made to the catalog
/// structure. Tools consuming the catalog should check this field and handle
/// version mismatches appropriately.
pub const CATALOG_SCHEMA_VERSION: u32 = 1;

/// The test catalog - a collection of all discovered tests with metadata.
///
/// The catalog is the top-level structure that contains all test entries
/// discovered from a workspace. It includes metadata about when it was
/// generated and what toolchain was used.
///
/// # JSON Serialization
///
/// The catalog serializes to JSON with the following structure:
///
/// ```json
/// {
///   "version": 1,
///   "generated_at": "2025-01-19T12:34:56Z",
///   "toolchain": {
///     "channel": "nightly-2024-01-15",
///     "rustc_version": "rustc 1.77.0-nightly"
///   },
///   "entries": [...]
/// }
/// ```
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Catalog {
    /// Schema version for forward compatibility.
    ///
    /// This allows tools to detect version mismatches and handle them
    /// appropriately (e.g., warning about missing fields in older versions).
    pub version: u32,

    /// When the catalog was generated (ISO 8601 format).
    ///
    /// Example: `"2025-01-19T12:34:56Z"`
    pub generated_at: String,

    /// Toolchain information (optional).
    ///
    /// Contains information about the Rust toolchain used to generate
    /// the rustdoc JSON that the catalog was built from.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub toolchain: Option<ToolchainInfo>,

    /// All catalog entries.
    ///
    /// Each entry represents a single test function discovered in the workspace.
    pub entries: Vec<CatalogEntry>,
}

impl Default for Catalog {
    fn default() -> Self {
        Self::new()
    }
}

impl Catalog {
    /// Create a new empty catalog with the current version.
    ///
    /// The `generated_at` timestamp is set to the current UTC time.
    ///
    /// # Example
    ///
    /// ```
    /// use cargo_test_catalog::catalog::Catalog;
    ///
    /// let catalog = Catalog::new();
    /// assert_eq!(catalog.version, 1);
    /// assert!(catalog.entries.is_empty());
    /// ```
    pub fn new() -> Self {
        Self {
            version: Self::current_version(),
            generated_at: Utc::now().to_rfc3339(),
            toolchain: None,
            entries: Vec::new(),
        }
    }

    /// Create a new catalog with the given entries.
    ///
    /// # Arguments
    ///
    /// * `entries` - The catalog entries to include.
    /// * `toolchain` - Optional toolchain information.
    ///
    /// # Example
    ///
    /// ```
    /// use cargo_test_catalog::catalog::{Catalog, CatalogEntry, ToolchainInfo};
    ///
    /// let toolchain = ToolchainInfo {
    ///     channel: "stable".to_string(),
    ///     rustc_version: Some("rustc 1.75.0".to_string()),
    /// };
    ///
    /// let catalog = Catalog::new_with_entries(vec![], Some(toolchain));
    /// assert!(catalog.toolchain.is_some());
    /// ```
    pub fn new_with_entries(entries: Vec<CatalogEntry>, toolchain: Option<ToolchainInfo>) -> Self {
        Self {
            version: Self::current_version(),
            generated_at: Utc::now().to_rfc3339(),
            toolchain,
            entries,
        }
    }

    /// Create a catalog from discovered test functions.
    ///
    /// This is a convenience method that converts a collection of `TestFunction`
    /// structs into `CatalogEntry` structs and wraps them in a `Catalog`.
    ///
    /// # Arguments
    ///
    /// * `tests` - The test functions to include in the catalog.
    /// * `package` - The package (crate) name.
    /// * `target_kind` - The target kind (e.g., "lib", "test", "bin").
    /// * `target_name` - The target name.
    /// * `toolchain` - Optional toolchain information.
    ///
    /// # Example
    ///
    /// ```no_run
    /// use cargo_test_catalog::catalog::Catalog;
    /// use cargo_test_catalog::parse::parse_rustdoc_json;
    /// use cargo_test_catalog::test_discovery::find_all_tests;
    /// use std::path::Path;
    ///
    /// let krate = parse_rustdoc_json(Path::new("target/doc/my_crate.json"))?;
    /// let tests = find_all_tests(&krate);
    ///
    /// let catalog = Catalog::from_tests(tests, "my_crate", "lib", "my_crate", None);
    /// # Ok::<(), anyhow::Error>(())
    /// ```
    pub fn from_tests(
        tests: Vec<TestFunction>,
        package: &str,
        target_kind: &str,
        target_name: &str,
        toolchain: Option<ToolchainInfo>,
    ) -> Self {
        let entries = tests
            .into_iter()
            .map(|test| CatalogEntry::from_test_function(test, package, target_kind, target_name))
            .collect();

        Self::new_with_entries(entries, toolchain)
    }

    /// Add an entry to the catalog.
    ///
    /// # Arguments
    ///
    /// * `entry` - The catalog entry to add.
    ///
    /// # Example
    ///
    /// ```
    /// use cargo_test_catalog::catalog::{Catalog, CatalogEntry, Origin, TestAttrs};
    ///
    /// let mut catalog = Catalog::new();
    ///
    /// let entry = CatalogEntry {
    ///     id: "my_crate/lib:my_crate::test_foo".to_string(),
    ///     package: "my_crate".to_string(),
    ///     target_kind: "lib".to_string(),
    ///     target_name: "my_crate".to_string(),
    ///     path: "test_foo".to_string(),
    ///     summary: Some("Test description".to_string()),
    ///     details_markdown: None,
    ///     tags: vec![],
    ///     owner: None,
    ///     ticket: None,
    ///     timeout: None,
    ///     attrs: TestAttrs::default(),
    ///     source: None,
    ///     origin: Origin::Rustdoc,
    /// };
    ///
    /// catalog.add_entry(entry);
    /// assert_eq!(catalog.entries.len(), 1);
    /// ```
    pub fn add_entry(&mut self, entry: CatalogEntry) {
        self.entries.push(entry);
    }

    /// Get the current schema version.
    ///
    /// This is a const function that returns the current catalog schema version.
    ///
    /// # Example
    ///
    /// ```
    /// use cargo_test_catalog::catalog::Catalog;
    ///
    /// assert_eq!(Catalog::current_version(), 1);
    /// ```
    pub const fn current_version() -> u32 {
        CATALOG_SCHEMA_VERSION
    }

    /// Get the number of entries in the catalog.
    ///
    /// # Example
    ///
    /// ```
    /// use cargo_test_catalog::catalog::Catalog;
    ///
    /// let catalog = Catalog::new();
    /// assert_eq!(catalog.len(), 0);
    /// ```
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Check if the catalog is empty.
    ///
    /// # Example
    ///
    /// ```
    /// use cargo_test_catalog::catalog::Catalog;
    ///
    /// let catalog = Catalog::new();
    /// assert!(catalog.is_empty());
    /// ```
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

/// Information about the Rust toolchain used to generate the catalog.
///
/// This information is useful for reproducibility and debugging, as rustdoc
/// JSON format can vary between compiler versions.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ToolchainInfo {
    /// The toolchain channel (e.g., "nightly-2024-01-15", "stable", "beta").
    pub channel: String,

    /// The rustc version string (e.g., "rustc 1.77.0-nightly").
    ///
    /// This is optional because it may not always be available.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rustc_version: Option<String>,
}

/// A single test entry in the catalog.
///
/// Each entry represents a discovered test function with all its associated
/// metadata. The entry includes a stable unique identifier that can be used
/// to reference the test across different runs of the catalog generator.
///
/// # ID Format
///
/// The ID follows the format: `{package}/{target_kind}:{target_name}::{path}`
///
/// This format ensures:
/// - Uniqueness across the entire workspace
/// - Stability across regenerations (same test = same ID)
/// - Human readability for debugging
///
/// # Example
///
/// ```
/// use cargo_test_catalog::catalog::{CatalogEntry, Origin, TestAttrs, Source};
/// use std::path::PathBuf;
///
/// let entry = CatalogEntry {
///     id: "my_crate/test:integration_tests::auth::test_login".to_string(),
///     package: "my_crate".to_string(),
///     target_kind: "test".to_string(),
///     target_name: "integration_tests".to_string(),
///     path: "auth::test_login".to_string(),
///     summary: Some("Test that login works correctly.".to_string()),
///     details_markdown: Some("Test that login works correctly.\n\nVerifies the auth flow.".to_string()),
///     tags: vec!["auth".to_string(), "smoke".to_string()],
///     owner: Some("security-team".to_string()),
///     ticket: Some("JIRA-1234".to_string()),
///     timeout: Some("30s".to_string()),
///     attrs: TestAttrs { ignore: false, should_panic: false },
///     source: Some(Source { file: PathBuf::from("tests/auth.rs"), line: 42 }),
///     origin: Origin::Rustdoc,
/// };
/// ```
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CatalogEntry {
    /// Stable unique identifier for the test.
    ///
    /// Format: `{package}/{target_kind}:{target_name}::{path}`
    ///
    /// Examples:
    /// - `my_crate/lib:my_crate::tests::test_foo`
    /// - `my_crate/test:integration_tests::auth::test_login`
    pub id: String,

    /// The package (crate) name.
    ///
    /// This is the name from the Cargo.toml `[package]` section.
    pub package: String,

    /// The target kind.
    ///
    /// Common values:
    /// - `"lib"` - Library target
    /// - `"bin"` - Binary target
    /// - `"test"` - Integration test target
    /// - `"bench"` - Benchmark target
    /// - `"example"` - Example target
    pub target_kind: String,

    /// The target name.
    ///
    /// For library targets, this is typically the crate name.
    /// For integration tests, this is the test file name (without extension).
    /// For binaries, this is the binary name.
    pub target_name: String,

    /// Module path within the crate.
    ///
    /// This is the path used to run the specific test with `cargo test`.
    /// Format: `module::submodule::test_name`
    ///
    /// Example: `auth::test_login_success`
    pub path: String,

    /// Short summary from doc comment (first line).
    ///
    /// This is the first non-empty, non-directive line from the test's
    /// documentation comment. Useful for displaying in test reports.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,

    /// Full documentation as markdown.
    ///
    /// This includes the entire documentation comment with directive lines
    /// removed. Preserves markdown formatting for rendering.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub details_markdown: Option<String>,

    /// Classification tags.
    ///
    /// Tags extracted from `@tag` directives in the doc comment.
    /// Examples: `["smoke", "regression", "slow"]`
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,

    /// Test owner (team or individual).
    ///
    /// Extracted from `@owner` directive in the doc comment.
    /// Example: `"security-team"`
    #[serde(skip_serializing_if = "Option::is_none")]
    pub owner: Option<String>,

    /// Associated ticket/issue.
    ///
    /// Extracted from `@ticket` directive in the doc comment.
    /// Example: `"JIRA-1234"` or `"GH-567"`
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ticket: Option<String>,

    /// Timeout specification.
    ///
    /// Extracted from `@timeout` directive in the doc comment.
    /// The value is stored as-is and not validated.
    /// Example: `"30s"` or `"5m"`
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timeout: Option<String>,

    /// Test attributes extracted from Rust attributes.
    pub attrs: TestAttrs,

    /// Source location information.
    ///
    /// Contains the file path and line number where the test is defined.
    /// This is `None` if the test was generated by a macro or if rustdoc
    /// didn't provide location information.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<Source>,

    /// Origin of this test entry.
    ///
    /// Indicates where the catalog entry came from (e.g., rustdoc JSON,
    /// external YAML file).
    pub origin: Origin,
}

impl CatalogEntry {
    /// Create a catalog entry from a `TestFunction`.
    ///
    /// This converts the internal `TestFunction` representation to the
    /// serializable `CatalogEntry` format, generating the stable ID.
    ///
    /// # Arguments
    ///
    /// * `test` - The test function to convert.
    /// * `package` - The package (crate) name.
    /// * `target_kind` - The target kind (e.g., "lib", "test", "bin").
    /// * `target_name` - The target name.
    ///
    /// # Example
    ///
    /// ```no_run
    /// use cargo_test_catalog::catalog::CatalogEntry;
    /// use cargo_test_catalog::parse::parse_rustdoc_json;
    /// use cargo_test_catalog::test_discovery::find_all_tests;
    /// use std::path::Path;
    ///
    /// let krate = parse_rustdoc_json(Path::new("target/doc/my_crate.json"))?;
    /// let tests = find_all_tests(&krate);
    ///
    /// for test in tests {
    ///     let entry = CatalogEntry::from_test_function(test, "my_crate", "lib", "my_crate");
    ///     println!("Entry ID: {}", entry.id);
    /// }
    /// # Ok::<(), anyhow::Error>(())
    /// ```
    pub fn from_test_function(
        test: TestFunction,
        package: &str,
        target_kind: &str,
        target_name: &str,
    ) -> Self {
        let id = generate_id(package, target_kind, target_name, &test.path);

        let source = test.source.map(|loc| Source {
            file: loc.file,
            line: loc.line,
        });

        Self {
            id,
            package: package.to_string(),
            target_kind: target_kind.to_string(),
            target_name: target_name.to_string(),
            path: test.path,
            summary: test.docs.summary,
            details_markdown: test.docs.details_markdown,
            tags: test.docs.directives.tags,
            owner: test.docs.directives.owner,
            ticket: test.docs.directives.ticket,
            timeout: test.docs.directives.timeout,
            attrs: TestAttrs {
                ignore: test.attrs.is_ignored,
                should_panic: test.attrs.should_panic,
            },
            source,
            origin: Origin::Rustdoc,
        }
    }
}

/// Test attributes extracted from Rust attributes.
///
/// These are the common test attributes that affect test execution behavior.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct TestAttrs {
    /// Has `#[ignore]` attribute.
    ///
    /// Ignored tests are compiled but not run by default.
    /// They can be run with `cargo test -- --ignored`.
    #[serde(default, skip_serializing_if = "is_false")]
    pub ignore: bool,

    /// Has `#[should_panic]` attribute.
    ///
    /// Tests with this attribute are expected to panic; they pass if they do
    /// and fail if they don't.
    #[serde(default, skip_serializing_if = "is_false")]
    pub should_panic: bool,
}

/// Helper function for serde skip_serializing_if.
fn is_false(b: &bool) -> bool {
    !*b
}

/// Source location information.
///
/// Contains the file path and line number where a test is defined.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Source {
    /// Source file path (relative to workspace root).
    ///
    /// This path is as provided by rustdoc, typically relative to the
    /// workspace root.
    pub file: PathBuf,

    /// Line number where the test function starts (1-indexed).
    pub line: u32,
}

/// Origin of a catalog entry.
///
/// This enum tracks where a catalog entry came from, which is useful for
/// debugging and for distinguishing between different sources of test
/// metadata (e.g., rustdoc vs. external YAML files).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Origin {
    /// Discovered from rustdoc JSON.
    ///
    /// The test was found by parsing rustdoc JSON output.
    Rustdoc,

    /// Defined in external YAML file (future).
    ///
    /// Reserved for future use when external YAML test definitions
    /// are supported.
    ExternalYaml,
}

/// Generate a stable unique identifier for a test.
///
/// The ID format is: `{package}/{target_kind}:{target_name}::{path}`
///
/// This format ensures:
/// - **Uniqueness**: The combination of package, target, and path uniquely
///   identifies a test within a workspace.
/// - **Stability**: The same test will always produce the same ID.
/// - **Determinism**: Multiple runs will generate identical IDs for the same tests.
/// - **Readability**: The ID is human-readable and provides context about
///   where the test is located.
///
/// # Arguments
///
/// * `package` - The package (crate) name.
/// * `target_kind` - The target kind (e.g., "lib", "test", "bin").
/// * `target_name` - The target name.
/// * `path` - The module path to the test function.
///
/// # Returns
///
/// A stable unique identifier string.
///
/// # Example
///
/// ```
/// use cargo_test_catalog::catalog::generate_id;
///
/// // Library test
/// let id = generate_id("my_crate", "lib", "my_crate", "tests::test_foo");
/// assert_eq!(id, "my_crate/lib:my_crate::tests::test_foo");
///
/// // Integration test
/// let id = generate_id("my_crate", "test", "integration_tests", "auth::test_login");
/// assert_eq!(id, "my_crate/test:integration_tests::auth::test_login");
///
/// // Binary test
/// let id = generate_id("my_crate", "bin", "my_app", "cli::test_help");
/// assert_eq!(id, "my_crate/bin:my_app::cli::test_help");
/// ```
pub fn generate_id(package: &str, target_kind: &str, target_name: &str, path: &str) -> String {
    format!("{}/{target_kind}:{target_name}::{path}", package)
}

#[cfg(test)]
mod tests {
    use super::*;

    // =========================================================================
    // ID Generation Tests
    // =========================================================================

    #[test]
    fn test_generate_id_library() {
        let id = generate_id("my_crate", "lib", "my_crate", "tests::test_foo");
        assert_eq!(id, "my_crate/lib:my_crate::tests::test_foo");
    }

    #[test]
    fn test_generate_id_integration_test() {
        let id = generate_id(
            "my_crate",
            "test",
            "integration_tests",
            "auth::test_login_success",
        );
        assert_eq!(
            id,
            "my_crate/test:integration_tests::auth::test_login_success"
        );
    }

    #[test]
    fn test_generate_id_binary() {
        let id = generate_id("my_crate", "bin", "my_app", "tests::test_cli");
        assert_eq!(id, "my_crate/bin:my_app::tests::test_cli");
    }

    #[test]
    fn test_generate_id_deterministic() {
        // Generate the same ID multiple times
        let id1 = generate_id("pkg", "lib", "pkg", "mod::test");
        let id2 = generate_id("pkg", "lib", "pkg", "mod::test");
        let id3 = generate_id("pkg", "lib", "pkg", "mod::test");

        assert_eq!(id1, id2);
        assert_eq!(id2, id3);
    }

    #[test]
    fn test_generate_id_different_packages() {
        let id1 = generate_id("crate_a", "lib", "crate_a", "test_foo");
        let id2 = generate_id("crate_b", "lib", "crate_b", "test_foo");

        assert_ne!(id1, id2);
    }

    #[test]
    fn test_generate_id_different_targets() {
        let id1 = generate_id("my_crate", "lib", "my_crate", "test_foo");
        let id2 = generate_id("my_crate", "test", "tests", "test_foo");

        assert_ne!(id1, id2);
    }

    // =========================================================================
    // Catalog Tests
    // =========================================================================

    #[test]
    fn test_catalog_new() {
        let catalog = Catalog::new();

        assert_eq!(catalog.version, CATALOG_SCHEMA_VERSION);
        assert!(!catalog.generated_at.is_empty());
        assert!(catalog.toolchain.is_none());
        assert!(catalog.entries.is_empty());
    }

    #[test]
    fn test_catalog_default() {
        let catalog = Catalog::default();
        assert_eq!(catalog.version, CATALOG_SCHEMA_VERSION);
    }

    #[test]
    fn test_catalog_current_version() {
        assert_eq!(Catalog::current_version(), 1);
    }

    #[test]
    fn test_catalog_add_entry() {
        let mut catalog = Catalog::new();

        let entry = CatalogEntry {
            id: "pkg/lib:pkg::test".to_string(),
            package: "pkg".to_string(),
            target_kind: "lib".to_string(),
            target_name: "pkg".to_string(),
            path: "test".to_string(),
            summary: None,
            details_markdown: None,
            tags: vec![],
            owner: None,
            ticket: None,
            timeout: None,
            attrs: TestAttrs::default(),
            source: None,
            origin: Origin::Rustdoc,
        };

        catalog.add_entry(entry);

        assert_eq!(catalog.len(), 1);
        assert!(!catalog.is_empty());
    }

    #[test]
    fn test_catalog_new_with_entries() {
        let entries = vec![CatalogEntry {
            id: "pkg/lib:pkg::test".to_string(),
            package: "pkg".to_string(),
            target_kind: "lib".to_string(),
            target_name: "pkg".to_string(),
            path: "test".to_string(),
            summary: None,
            details_markdown: None,
            tags: vec![],
            owner: None,
            ticket: None,
            timeout: None,
            attrs: TestAttrs::default(),
            source: None,
            origin: Origin::Rustdoc,
        }];

        let toolchain = ToolchainInfo {
            channel: "stable".to_string(),
            rustc_version: Some("rustc 1.75.0".to_string()),
        };

        let catalog = Catalog::new_with_entries(entries, Some(toolchain.clone()));

        assert_eq!(catalog.len(), 1);
        assert_eq!(catalog.toolchain, Some(toolchain));
    }

    // =========================================================================
    // TestAttrs Tests
    // =========================================================================

    #[test]
    fn test_attrs_default() {
        let attrs = TestAttrs::default();

        assert!(!attrs.ignore);
        assert!(!attrs.should_panic);
    }

    // =========================================================================
    // Origin Tests
    // =========================================================================

    #[test]
    fn test_origin_serialization() {
        let rustdoc = Origin::Rustdoc;
        let external = Origin::ExternalYaml;

        assert_eq!(serde_json::to_string(&rustdoc).unwrap(), "\"rustdoc\"");
        assert_eq!(
            serde_json::to_string(&external).unwrap(),
            "\"external_yaml\""
        );
    }

    // =========================================================================
    // Serialization Tests
    // =========================================================================

    #[test]
    fn test_catalog_entry_serialization_roundtrip() {
        let entry = CatalogEntry {
            id: "my_crate/test:integration::auth::test_login".to_string(),
            package: "my_crate".to_string(),
            target_kind: "test".to_string(),
            target_name: "integration".to_string(),
            path: "auth::test_login".to_string(),
            summary: Some("Test login functionality.".to_string()),
            details_markdown: Some("Test login functionality.\n\nMore details.".to_string()),
            tags: vec!["auth".to_string(), "smoke".to_string()],
            owner: Some("security-team".to_string()),
            ticket: Some("JIRA-1234".to_string()),
            timeout: Some("30s".to_string()),
            attrs: TestAttrs {
                ignore: true,
                should_panic: false,
            },
            source: Some(Source {
                file: PathBuf::from("tests/auth.rs"),
                line: 42,
            }),
            origin: Origin::Rustdoc,
        };

        // Serialize to JSON
        let json = serde_json::to_string_pretty(&entry).unwrap();

        // Deserialize back
        let deserialized: CatalogEntry = serde_json::from_str(&json).unwrap();

        assert_eq!(entry, deserialized);
    }

    #[test]
    fn test_catalog_serialization_roundtrip() {
        let entries = vec![
            CatalogEntry {
                id: "crate_a/lib:crate_a::test_one".to_string(),
                package: "crate_a".to_string(),
                target_kind: "lib".to_string(),
                target_name: "crate_a".to_string(),
                path: "test_one".to_string(),
                summary: Some("First test.".to_string()),
                details_markdown: None,
                tags: vec!["smoke".to_string()],
                owner: None,
                ticket: None,
                timeout: None,
                attrs: TestAttrs::default(),
                source: None,
                origin: Origin::Rustdoc,
            },
            CatalogEntry {
                id: "crate_a/lib:crate_a::test_two".to_string(),
                package: "crate_a".to_string(),
                target_kind: "lib".to_string(),
                target_name: "crate_a".to_string(),
                path: "test_two".to_string(),
                summary: None,
                details_markdown: None,
                tags: vec![],
                owner: Some("team-b".to_string()),
                ticket: None,
                timeout: None,
                attrs: TestAttrs {
                    ignore: false,
                    should_panic: true,
                },
                source: Some(Source {
                    file: PathBuf::from("src/lib.rs"),
                    line: 100,
                }),
                origin: Origin::Rustdoc,
            },
        ];

        let toolchain = ToolchainInfo {
            channel: "nightly-2024-01-15".to_string(),
            rustc_version: Some("rustc 1.77.0-nightly".to_string()),
        };

        let catalog = Catalog::new_with_entries(entries, Some(toolchain));

        // Serialize to JSON
        let json = serde_json::to_string_pretty(&catalog).unwrap();

        // Deserialize back
        let deserialized: Catalog = serde_json::from_str(&json).unwrap();

        assert_eq!(catalog.version, deserialized.version);
        assert_eq!(catalog.toolchain, deserialized.toolchain);
        assert_eq!(catalog.entries.len(), deserialized.entries.len());

        for (orig, deser) in catalog.entries.iter().zip(deserialized.entries.iter()) {
            assert_eq!(orig, deser);
        }
    }

    #[test]
    fn test_catalog_json_structure() {
        let catalog = Catalog::new();

        let json = serde_json::to_value(&catalog).unwrap();

        // Verify required fields are present
        assert!(json.get("version").is_some());
        assert!(json.get("generated_at").is_some());
        assert!(json.get("entries").is_some());

        // Verify version field value
        assert_eq!(json["version"], 1);

        // Verify entries is an array
        assert!(json["entries"].is_array());
    }

    #[test]
    fn test_skip_serializing_empty_optional_fields() {
        let entry = CatalogEntry {
            id: "pkg/lib:pkg::test".to_string(),
            package: "pkg".to_string(),
            target_kind: "lib".to_string(),
            target_name: "pkg".to_string(),
            path: "test".to_string(),
            summary: None,
            details_markdown: None,
            tags: vec![],
            owner: None,
            ticket: None,
            timeout: None,
            attrs: TestAttrs::default(),
            source: None,
            origin: Origin::Rustdoc,
        };

        let json = serde_json::to_value(&entry).unwrap();

        // Optional fields should not be present when None/empty
        assert!(json.get("summary").is_none());
        assert!(json.get("details_markdown").is_none());
        assert!(json.get("tags").is_none()); // skip_serializing_if Vec::is_empty
        assert!(json.get("owner").is_none());
        assert!(json.get("ticket").is_none());
        assert!(json.get("timeout").is_none());
        assert!(json.get("source").is_none());

        // But ignore and should_panic should not be present when false
        let attrs_json = &json["attrs"];
        assert!(attrs_json.get("ignore").is_none());
        assert!(attrs_json.get("should_panic").is_none());
    }

    #[test]
    fn test_serialize_fields_when_populated() {
        let entry = CatalogEntry {
            id: "pkg/lib:pkg::test".to_string(),
            package: "pkg".to_string(),
            target_kind: "lib".to_string(),
            target_name: "pkg".to_string(),
            path: "test".to_string(),
            summary: Some("Summary".to_string()),
            details_markdown: Some("Details".to_string()),
            tags: vec!["smoke".to_string()],
            owner: Some("team".to_string()),
            ticket: Some("JIRA-1".to_string()),
            timeout: Some("10s".to_string()),
            attrs: TestAttrs {
                ignore: true,
                should_panic: true,
            },
            source: Some(Source {
                file: PathBuf::from("src/lib.rs"),
                line: 10,
            }),
            origin: Origin::Rustdoc,
        };

        let json = serde_json::to_value(&entry).unwrap();

        // All fields should be present when populated
        assert!(json.get("summary").is_some());
        assert!(json.get("details_markdown").is_some());
        assert!(json.get("tags").is_some());
        assert!(json.get("owner").is_some());
        assert!(json.get("ticket").is_some());
        assert!(json.get("timeout").is_some());
        assert!(json.get("source").is_some());

        let attrs_json = &json["attrs"];
        assert!(attrs_json.get("ignore").is_some());
        assert!(attrs_json.get("should_panic").is_some());
    }
}
