// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Nextest filter expression generation from catalog queries.
//!
//! This module provides functionality for generating nextest-compatible filter
//! expressions from test catalog entries. The generated expressions can be used
//! with `cargo nextest run -E` to selectively run tests based on catalog metadata.
//!
//! # Nextest Filter Syntax
//!
//! Nextest uses a filter expression language documented at:
//! <https://nexte.st/docs/filtersets/reference/>
//!
//! The basic syntax for matching tests by name is:
//! - `test(pattern)` - Match tests whose name contains the literal string
//! - `test(/regex/)` - Match tests whose name matches the regex pattern
//!
//! Multiple patterns can be combined with:
//! - `|` (OR) - Match if any pattern matches
//! - `&` (AND) - Match if all patterns match
//! - `!` (NOT) - Negate the pattern
//!
//! # External Test Naming Convention
//!
//! External tests defined in YAML files are run through a harness that names them
//! with an `ext::` prefix. For example, an external test with ID `db_migration`
//! would be named `ext::db_migration` in the test output.
//!
//! This module generates filter expressions that match these test names using
//! regex patterns to ensure exact matching.
//!
//! # Example
//!
//! ```no_run
//! use std::path::PathBuf;
//! use cargo_test_catalog::nextest_filter::{NextestFilterConfig, run_nextest_filter};
//!
//! let config = NextestFilterConfig {
//!     workspace_path: PathBuf::from("/path/to/workspace"),
//!     tags: vec!["slow".to_string()],
//!     package: None,
//!     origin: None,
//!     yaml_path: None,
//! };
//!
//! let filter = run_nextest_filter(&config)?;
//! // Output: test(/ext::db_migration/) | test(/ext::heavy_computation/)
//! # Ok::<(), anyhow::Error>(())
//! ```

use std::path::PathBuf;

use anyhow::{Context, Result};

use crate::catalog::{CatalogEntry, Origin};
use crate::export::{extract_yaml_catalog_entries, merge_catalog_entries};
use crate::filter::{FilterConfig, apply_filters};
use crate::rust_discovery::discover_catalog_entries_from_source;

/// Configuration for the nextest-filter command.
///
/// This struct contains all the parameters needed to generate a nextest
/// filter expression from the test catalog.
#[derive(Debug, Clone)]
pub struct NextestFilterConfig {
    /// Path to the workspace root.
    ///
    /// The workspace should contain Rust source files for discovery.
    pub workspace_path: PathBuf,

    /// Filter tests by tags (AND semantics).
    ///
    /// Multiple tags require ALL tags to be present on a test.
    pub tags: Vec<String>,

    /// Filter tests by package name (exact match).
    pub package: Option<String>,

    /// Filter tests by origin type.
    ///
    /// - `Some(Origin::ExternalYaml)` - Only external YAML tests
    /// - `Some(Origin::Source)` - Only source-discovered tests
    /// - `None` - All tests
    pub origin: Option<Origin>,

    /// Path to discover external YAML test definitions.
    ///
    /// If provided, YAML test definition files will be discovered from this
    /// directory and included in the filter generation.
    pub yaml_path: Option<PathBuf>,
}

/// Generate a nextest filter expression from catalog entries.
///
/// This function takes a slice of catalog entries and generates a nextest
/// filter expression that matches all the specified tests. The expression
/// uses regex patterns to ensure exact matching of test names.
///
/// # Nextest Filter Syntax
///
/// The generated expression follows nextest's filter syntax:
/// - Each test is matched with `test(/^pattern$/)` using anchored regex
/// - Multiple tests are combined with `|` (OR)
/// - Parentheses are used for grouping
///
/// # Test Name Patterns
///
/// For external YAML tests:
/// - Catalog ID: `ext/api_smoke` (uses `/` separator)
/// - Harness test name: `ext::api_smoke` (uses `::` separator)
/// - Generated pattern: `test(/^ext::api_smoke$/)`
///
/// For source-discovered tests:
/// - The test path is used directly as the pattern
/// - Example: `test(/^my_crate::tests::test_foo$/)`
///
/// # Arguments
///
/// * `entries` - The catalog entries to generate a filter for.
///
/// # Returns
///
/// A nextest filter expression string. If no entries are provided, returns
/// `none()` which matches no tests.
///
/// # Example
///
/// ```
/// use cargo_test_catalog::nextest_filter::generate_filter_expression;
/// use cargo_test_catalog::catalog::{CatalogEntry, Origin, TestAttrs};
///
/// let entries = vec![
///     CatalogEntry {
///         id: "ext/api_smoke".to_string(),
///         id_hash: None,
///         package: "external".to_string(),
///         target_kind: "external".to_string(),
///         target_name: "api_smoke".to_string(),
///         path: "api_smoke".to_string(),
///         summary: None,
///         details_markdown: None,
///         tags: vec!["smoke".to_string()],
///         owner: None,
///         ticket: None,
///         timeout: None,
///         attrs: TestAttrs::default(),
///         source: None,
///         origin: Origin::ExternalYaml,
///         origin_ref: None,
///     },
/// ];
///
/// let filter = generate_filter_expression(&entries);
/// assert_eq!(filter, "test(/^ext::api_smoke$/)");
/// ```
pub fn generate_filter_expression(entries: &[CatalogEntry]) -> String {
    if entries.is_empty() {
        // Return a filter that matches nothing
        // This is the nextest way to express "match no tests"
        return "none()".to_string();
    }

    let patterns: Vec<String> = entries
        .iter()
        .map(|entry| {
            let test_name = entry_to_test_name(entry);
            let escaped = escape_regex_pattern(&test_name);
            // Use anchored regex to match the exact test name
            format!("test(/^{}$/)", escaped)
        })
        .collect();

    // Join with OR operator
    if patterns.len() == 1 {
        patterns.into_iter().next().unwrap()
    } else {
        // Wrap in parentheses for clarity when used in larger expressions
        format!("({})", patterns.join(" | "))
    }
}

/// Convert a catalog entry to the test name as it appears in nextest output.
///
/// External YAML tests use the harness naming convention `ext::<id>`,
/// while source-discovered tests use their module path.
///
/// # Arguments
///
/// * `entry` - The catalog entry to convert.
///
/// # Returns
///
/// The test name as it would appear in nextest output.
fn entry_to_test_name(entry: &CatalogEntry) -> String {
    match entry.origin {
        Origin::ExternalYaml => {
            // External tests are named ext::<id> by the harness
            // The catalog ID is ext/<id>, so we extract the ID part
            if let Some(id) = entry.id.strip_prefix("ext/") {
                format!("ext::{}", id)
            } else {
                // Fallback: use the path field which should be the test ID
                format!("ext::{}", entry.path)
            }
        }
        Origin::Source => {
            // Source-discovered tests use their full module path
            // Format: target_name::path (e.g., my_crate::tests::test_foo)
            if entry.path.contains("::") {
                // Path already includes module separators
                format!("{}::{}", entry.target_name, entry.path)
            } else {
                // Simple path without module hierarchy
                format!("{}::{}", entry.target_name, entry.path)
            }
        }
    }
}

/// Escape special regex characters in a pattern.
///
/// Nextest uses regex patterns, so we need to escape any characters that
/// have special meaning in regex to ensure literal matching.
///
/// # Special Characters Escaped
///
/// The following characters are escaped with a backslash:
/// `\`, `.`, `*`, `+`, `?`, `^`, `$`, `{`, `}`, `[`, `]`, `(`, `)`, `|`, `/`
///
/// Note: We intentionally do NOT escape `::` since it's a common Rust path
/// separator and doesn't have special meaning in regex.
///
/// # Arguments
///
/// * `pattern` - The pattern to escape.
///
/// # Returns
///
/// The escaped pattern safe for use in a regex.
///
/// # Example
///
/// ```
/// use cargo_test_catalog::nextest_filter::escape_regex_pattern;
///
/// assert_eq!(escape_regex_pattern("test.foo"), r"test\.foo");
/// assert_eq!(escape_regex_pattern("my_crate::tests"), "my_crate::tests");
/// assert_eq!(escape_regex_pattern("test[1]"), r"test\[1\]");
/// ```
pub fn escape_regex_pattern(pattern: &str) -> String {
    let mut escaped = String::with_capacity(pattern.len() * 2);

    for ch in pattern.chars() {
        match ch {
            // Regex metacharacters that need escaping
            '\\' | '.' | '*' | '+' | '?' | '^' | '$' | '{' | '}' | '[' | ']' | '(' | ')' | '|'
            | '/' => {
                escaped.push('\\');
                escaped.push(ch);
            }
            // All other characters pass through unchanged
            _ => escaped.push(ch),
        }
    }

    escaped
}

/// Execute the nextest-filter command and return the filter expression.
///
/// This is the main entry point for the nextest-filter functionality. It:
///
/// 1. Discovers tests from source files in the workspace
/// 2. Optionally discovers YAML test definitions
/// 3. Merges all catalog entries
/// 4. Applies the specified filters (tags, package, origin)
/// 5. Generates a nextest filter expression
///
/// # Arguments
///
/// * `config` - Configuration specifying filters and paths.
///
/// # Returns
///
/// A nextest filter expression string that can be used with `cargo nextest run -E`.
///
/// # Errors
///
/// Returns an error if:
/// - The workspace path cannot be resolved
/// - JSON files cannot be parsed
/// - YAML discovery fails
/// - Filter configuration is invalid
///
/// # Example
///
/// ```no_run
/// use std::path::PathBuf;
/// use cargo_test_catalog::nextest_filter::{NextestFilterConfig, run_nextest_filter};
///
/// let config = NextestFilterConfig {
///     workspace_path: PathBuf::from("."),
///     tags: vec!["slow".to_string()],
///     package: None,
///     origin: None,
///     yaml_path: Some(PathBuf::from("tests/catalog")),
/// };
///
/// let filter = run_nextest_filter(&config)?;
/// println!("cargo nextest run -E \"{}\"", filter);
/// # Ok::<(), anyhow::Error>(())
/// ```
pub fn run_nextest_filter(config: &NextestFilterConfig) -> Result<String> {
    // Step 1: Discover catalog entries from source
    let source_entries = discover_catalog_entries_from_source(&config.workspace_path)?;

    // Step 2: Discover and extract YAML tests if yaml_path is configured
    let yaml_entries = if let Some(yaml_path) = &config.yaml_path {
        extract_yaml_catalog_entries(yaml_path).with_context(|| {
            format!("Failed to discover YAML tests from {}", yaml_path.display())
        })?
    } else {
        Vec::new()
    };

    // Step 3: Merge entries
    let all_entries = merge_catalog_entries(source_entries, yaml_entries)?;

    // Step 4: Build filter configuration and apply filters
    let filter_config = FilterConfig {
        tags: config.tags.clone(),
        package: config.package.clone(),
        target: None,
        origin: config.origin.clone(),
    };

    let filtered_entries = apply_filters(&all_entries, &filter_config);

    // Step 5: Generate the nextest filter expression
    let filter_expr = generate_filter_expression(&filtered_entries);

    Ok(filter_expr)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::TestAttrs;

    // =========================================================================
    // escape_regex_pattern Tests
    // =========================================================================

    /// Verifies simple strings pass through without escaping.
    #[test]
    fn test_escape_regex_pattern_simple() {
        // No special characters
        assert_eq!(escape_regex_pattern("test_foo"), "test_foo");
        assert_eq!(escape_regex_pattern("my_crate"), "my_crate");
    }

    /// Verifies colons are not escaped in Rust paths.
    #[test]
    fn test_escape_regex_pattern_colons() {
        // Colons should NOT be escaped (common in Rust paths)
        assert_eq!(escape_regex_pattern("my_crate::tests"), "my_crate::tests");
        assert_eq!(escape_regex_pattern("ext::api_smoke"), "ext::api_smoke");
    }

    /// Verifies regex special characters are properly escaped.
    #[test]
    fn test_escape_regex_pattern_special_chars() {
        // Dot
        assert_eq!(escape_regex_pattern("test.foo"), r"test\.foo");

        // Asterisk
        assert_eq!(escape_regex_pattern("test*"), r"test\*");

        // Question mark
        assert_eq!(escape_regex_pattern("test?"), r"test\?");

        // Plus
        assert_eq!(escape_regex_pattern("test+"), r"test\+");

        // Brackets
        assert_eq!(escape_regex_pattern("test[0]"), r"test\[0\]");

        // Braces
        assert_eq!(escape_regex_pattern("test{1,2}"), r"test\{1,2\}");

        // Parentheses
        assert_eq!(escape_regex_pattern("test(a)"), r"test\(a\)");

        // Pipe
        assert_eq!(escape_regex_pattern("a|b"), r"a\|b");

        // Caret and dollar
        assert_eq!(escape_regex_pattern("^test$"), r"\^test\$");

        // Backslash
        assert_eq!(escape_regex_pattern(r"test\foo"), r"test\\foo");

        // Forward slash (important for regex delimiters)
        assert_eq!(escape_regex_pattern("test/foo"), r"test\/foo");
    }

    /// Verifies combined path with brackets is escaped correctly.
    #[test]
    fn test_escape_regex_pattern_combined() {
        assert_eq!(
            escape_regex_pattern("my_crate::tests::test_foo[0]"),
            r"my_crate::tests::test_foo\[0\]"
        );
    }

    // =========================================================================
    // entry_to_test_name Tests
    // =========================================================================

    /// Verifies external YAML entry converts to ext:: prefix format.
    #[test]
    fn test_entry_to_test_name_external_yaml() {
        let entry = CatalogEntry {
            id_hash: None,
            id: "ext/api_smoke".to_string(),
            package: "external".to_string(),
            target_kind: "external".to_string(),
            target_name: "api_smoke".to_string(),
            path: "api_smoke".to_string(),
            summary: None,
            details_markdown: None,
            tags: vec![],
            owner: None,
            ticket: None,
            timeout: None,
            attrs: TestAttrs::default(),
            source: None,
            origin: Origin::ExternalYaml,
            origin_ref: None,
        };

        assert_eq!(entry_to_test_name(&entry), "ext::api_smoke");
    }

    /// Verifies external YAML entry with underscores in name.
    #[test]
    fn test_entry_to_test_name_external_yaml_with_underscores() {
        let entry = CatalogEntry {
            id_hash: None,
            id: "ext/db_migration_test".to_string(),
            package: "external".to_string(),
            target_kind: "external".to_string(),
            target_name: "db_migration_test".to_string(),
            path: "db_migration_test".to_string(),
            summary: None,
            details_markdown: None,
            tags: vec![],
            owner: None,
            ticket: None,
            timeout: None,
            attrs: TestAttrs::default(),
            source: None,
            origin: Origin::ExternalYaml,
            origin_ref: None,
        };

        assert_eq!(entry_to_test_name(&entry), "ext::db_migration_test");
    }

    /// Verifies source entry converts to module::test format.
    #[test]
    fn test_entry_to_test_name_source_simple() {
        let entry = CatalogEntry {
            id_hash: None,
            id: "my_crate/lib:my_crate::test_foo".to_string(),
            package: "my_crate".to_string(),
            target_kind: "lib".to_string(),
            target_name: "my_crate".to_string(),
            path: "test_foo".to_string(),
            summary: None,
            details_markdown: None,
            tags: vec![],
            owner: None,
            ticket: None,
            timeout: None,
            attrs: TestAttrs::default(),
            source: None,
            origin: Origin::Source,
            origin_ref: None,
        };

        assert_eq!(entry_to_test_name(&entry), "my_crate::test_foo");
    }

    /// Verifies nested source path preserves full module path.
    #[test]
    fn test_entry_to_test_name_source_nested() {
        let entry = CatalogEntry {
            id_hash: None,
            id: "my_crate/lib:my_crate::tests::unit::test_foo".to_string(),
            package: "my_crate".to_string(),
            target_kind: "lib".to_string(),
            target_name: "my_crate".to_string(),
            path: "tests::unit::test_foo".to_string(),
            summary: None,
            details_markdown: None,
            tags: vec![],
            owner: None,
            ticket: None,
            timeout: None,
            attrs: TestAttrs::default(),
            source: None,
            origin: Origin::Source,
            origin_ref: None,
        };

        assert_eq!(
            entry_to_test_name(&entry),
            "my_crate::tests::unit::test_foo"
        );
    }

    // =========================================================================
    // generate_filter_expression Tests
    // =========================================================================

    /// Verifies empty entries produces none() filter.
    #[test]
    fn test_generate_filter_expression_empty() {
        let entries: Vec<CatalogEntry> = vec![];
        let filter = generate_filter_expression(&entries);
        assert_eq!(filter, "none()");
    }

    /// Verifies single external entry generates test regex.
    #[test]
    fn test_generate_filter_expression_single_external() {
        let entries = vec![CatalogEntry {
            id_hash: None,
            id: "ext/api_smoke".to_string(),
            package: "external".to_string(),
            target_kind: "external".to_string(),
            target_name: "api_smoke".to_string(),
            path: "api_smoke".to_string(),
            summary: None,
            details_markdown: None,
            tags: vec![],
            owner: None,
            ticket: None,
            timeout: None,
            attrs: TestAttrs::default(),
            source: None,
            origin: Origin::ExternalYaml,
            origin_ref: None,
        }];

        let filter = generate_filter_expression(&entries);
        assert_eq!(filter, "test(/^ext::api_smoke$/)");
    }

    /// Verifies single source entry generates test regex.
    #[test]
    fn test_generate_filter_expression_single_source() {
        let entries = vec![CatalogEntry {
            id_hash: None,
            id: "my_crate/lib:my_crate::test_foo".to_string(),
            package: "my_crate".to_string(),
            target_kind: "lib".to_string(),
            target_name: "my_crate".to_string(),
            path: "test_foo".to_string(),
            summary: None,
            details_markdown: None,
            tags: vec![],
            owner: None,
            ticket: None,
            timeout: None,
            attrs: TestAttrs::default(),
            source: None,
            origin: Origin::Source,
            origin_ref: None,
        }];

        let filter = generate_filter_expression(&entries);
        assert_eq!(filter, "test(/^my_crate::test_foo$/)");
    }

    /// Verifies multiple entries generates OR-joined filter.
    #[test]
    fn test_generate_filter_expression_multiple() {
        let entries = vec![
            CatalogEntry {
                id_hash: None,
                id: "ext/api_smoke".to_string(),
                package: "external".to_string(),
                target_kind: "external".to_string(),
                target_name: "api_smoke".to_string(),
                path: "api_smoke".to_string(),
                summary: None,
                details_markdown: None,
                tags: vec!["slow".to_string()],
                owner: None,
                ticket: None,
                timeout: None,
                attrs: TestAttrs::default(),
                source: None,
                origin: Origin::ExternalYaml,
                origin_ref: None,
            },
            CatalogEntry {
                id_hash: None,
                id: "ext/db_migration".to_string(),
                package: "external".to_string(),
                target_kind: "external".to_string(),
                target_name: "db_migration".to_string(),
                path: "db_migration".to_string(),
                summary: None,
                details_markdown: None,
                tags: vec!["slow".to_string()],
                owner: None,
                ticket: None,
                timeout: None,
                attrs: TestAttrs::default(),
                source: None,
                origin: Origin::ExternalYaml,
                origin_ref: None,
            },
        ];

        let filter = generate_filter_expression(&entries);
        assert_eq!(
            filter,
            "(test(/^ext::api_smoke$/) | test(/^ext::db_migration$/))"
        );
    }

    /// Verifies mixed external and source entries combine correctly.
    #[test]
    fn test_generate_filter_expression_mixed_origins() {
        let entries = vec![
            CatalogEntry {
                id_hash: None,
                id: "ext/api_smoke".to_string(),
                package: "external".to_string(),
                target_kind: "external".to_string(),
                target_name: "api_smoke".to_string(),
                path: "api_smoke".to_string(),
                summary: None,
                details_markdown: None,
                tags: vec![],
                owner: None,
                ticket: None,
                timeout: None,
                attrs: TestAttrs::default(),
                source: None,
                origin: Origin::ExternalYaml,
                origin_ref: None,
            },
            CatalogEntry {
                id_hash: None,
                id: "my_crate/lib:my_crate::test_foo".to_string(),
                package: "my_crate".to_string(),
                target_kind: "lib".to_string(),
                target_name: "my_crate".to_string(),
                path: "test_foo".to_string(),
                summary: None,
                details_markdown: None,
                tags: vec![],
                owner: None,
                ticket: None,
                timeout: None,
                attrs: TestAttrs::default(),
                source: None,
                origin: Origin::Source,
                origin_ref: None,
            },
        ];

        let filter = generate_filter_expression(&entries);
        assert_eq!(
            filter,
            "(test(/^ext::api_smoke$/) | test(/^my_crate::test_foo$/))"
        );
    }

    /// Verifies special regex chars in test names are escaped.
    #[test]
    fn test_generate_filter_expression_special_chars_in_name() {
        // Test that special regex characters in test names are properly escaped
        let entries = vec![CatalogEntry {
            id_hash: None,
            id: "ext/test.with.dots".to_string(),
            package: "external".to_string(),
            target_kind: "external".to_string(),
            target_name: "test.with.dots".to_string(),
            path: "test.with.dots".to_string(),
            summary: None,
            details_markdown: None,
            tags: vec![],
            owner: None,
            ticket: None,
            timeout: None,
            attrs: TestAttrs::default(),
            source: None,
            origin: Origin::ExternalYaml,
            origin_ref: None,
        }];

        let filter = generate_filter_expression(&entries);
        // Dots should be escaped in the regex pattern
        assert_eq!(filter, r"test(/^ext::test\.with\.dots$/)");
    }

    // =========================================================================
    // NextestFilterConfig Tests
    // =========================================================================

    /// Verifies NextestFilterConfig with empty filters.
    #[test]
    fn test_nextest_filter_config_default() {
        use std::path::PathBuf;

        let config = NextestFilterConfig {
            workspace_path: PathBuf::from("."),
            tags: vec![],
            package: None,
            origin: None,
            yaml_path: None,
        };

        assert!(config.tags.is_empty());
        assert!(config.package.is_none());
        assert!(config.origin.is_none());
        assert!(config.yaml_path.is_none());
    }

    /// Verifies NextestFilterConfig with all filter options set.
    #[test]
    fn test_nextest_filter_config_with_filters() {
        use std::path::PathBuf;

        let config = NextestFilterConfig {
            workspace_path: PathBuf::from("/workspace"),
            tags: vec!["slow".to_string(), "integration".to_string()],
            package: Some("my_crate".to_string()),
            origin: Some(Origin::ExternalYaml),
            yaml_path: Some(PathBuf::from("tests/catalog")),
        };

        assert_eq!(config.tags, vec!["slow", "integration"]);
        assert_eq!(config.package, Some("my_crate".to_string()));
        assert_eq!(config.origin, Some(Origin::ExternalYaml));
        assert_eq!(config.yaml_path, Some(PathBuf::from("tests/catalog")));
    }

    // =========================================================================
    // Integration-style Tests (using mock data)
    // =========================================================================

    /// Verifies tag filtering produces correct nextest filter.
    #[test]
    fn test_filter_and_generate_by_tag() {
        // Simulate filtering by tag and generating expression
        let all_entries = vec![
            CatalogEntry {
                id_hash: None,
                id: "ext/api_smoke".to_string(),
                package: "external".to_string(),
                target_kind: "external".to_string(),
                target_name: "api_smoke".to_string(),
                path: "api_smoke".to_string(),
                summary: None,
                details_markdown: None,
                tags: vec!["smoke".to_string()],
                owner: None,
                ticket: None,
                timeout: None,
                attrs: TestAttrs::default(),
                source: None,
                origin: Origin::ExternalYaml,
                origin_ref: None,
            },
            CatalogEntry {
                id_hash: None,
                id: "ext/db_migration".to_string(),
                package: "external".to_string(),
                target_kind: "external".to_string(),
                target_name: "db_migration".to_string(),
                path: "db_migration".to_string(),
                summary: None,
                details_markdown: None,
                tags: vec!["slow".to_string()],
                owner: None,
                ticket: None,
                timeout: None,
                attrs: TestAttrs::default(),
                source: None,
                origin: Origin::ExternalYaml,
                origin_ref: None,
            },
            CatalogEntry {
                id_hash: None,
                id: "ext/heavy_computation".to_string(),
                package: "external".to_string(),
                target_kind: "external".to_string(),
                target_name: "heavy_computation".to_string(),
                path: "heavy_computation".to_string(),
                summary: None,
                details_markdown: None,
                tags: vec!["slow".to_string()],
                owner: None,
                ticket: None,
                timeout: None,
                attrs: TestAttrs::default(),
                source: None,
                origin: Origin::ExternalYaml,
                origin_ref: None,
            },
        ];

        // Filter by "slow" tag
        let filter_config = FilterConfig {
            tags: vec!["slow".to_string()],
            package: None,
            target: None,
            origin: None,
        };

        let filtered = apply_filters(&all_entries, &filter_config);
        assert_eq!(filtered.len(), 2);

        let filter_expr = generate_filter_expression(&filtered);
        assert_eq!(
            filter_expr,
            "(test(/^ext::db_migration$/) | test(/^ext::heavy_computation$/))"
        );
    }

    /// Verifies external origin filter excludes source tests.
    #[test]
    fn test_filter_and_generate_external_only() {
        let all_entries = vec![
            CatalogEntry {
                id_hash: None,
                id: "ext/api_smoke".to_string(),
                package: "external".to_string(),
                target_kind: "external".to_string(),
                target_name: "api_smoke".to_string(),
                path: "api_smoke".to_string(),
                summary: None,
                details_markdown: None,
                tags: vec![],
                owner: None,
                ticket: None,
                timeout: None,
                attrs: TestAttrs::default(),
                source: None,
                origin: Origin::ExternalYaml,
                origin_ref: None,
            },
            CatalogEntry {
                id_hash: None,
                id: "my_crate/lib:my_crate::test_foo".to_string(),
                package: "my_crate".to_string(),
                target_kind: "lib".to_string(),
                target_name: "my_crate".to_string(),
                path: "test_foo".to_string(),
                summary: None,
                details_markdown: None,
                tags: vec![],
                owner: None,
                ticket: None,
                timeout: None,
                attrs: TestAttrs::default(),
                source: None,
                origin: Origin::Source,
                origin_ref: None,
            },
        ];

        // Filter to external only
        let filter_config = FilterConfig {
            tags: vec![],
            package: None,
            target: None,
            origin: Some(Origin::ExternalYaml),
        };

        let filtered = apply_filters(&all_entries, &filter_config);
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0].origin, Origin::ExternalYaml);

        let filter_expr = generate_filter_expression(&filtered);
        assert_eq!(filter_expr, "test(/^ext::api_smoke$/)");
    }

    /// Verifies no matches produces none() filter expression.
    #[test]
    fn test_filter_and_generate_no_matches() {
        let all_entries = vec![CatalogEntry {
            id_hash: None,
            id: "ext/api_smoke".to_string(),
            package: "external".to_string(),
            target_kind: "external".to_string(),
            target_name: "api_smoke".to_string(),
            path: "api_smoke".to_string(),
            summary: None,
            details_markdown: None,
            tags: vec!["smoke".to_string()],
            owner: None,
            ticket: None,
            timeout: None,
            attrs: TestAttrs::default(),
            source: None,
            origin: Origin::ExternalYaml,
            origin_ref: None,
        }];

        // Filter by tag that doesn't exist
        let filter_config = FilterConfig {
            tags: vec!["nonexistent".to_string()],
            package: None,
            target: None,
            origin: None,
        };

        let filtered = apply_filters(&all_entries, &filter_config);
        assert!(filtered.is_empty());

        let filter_expr = generate_filter_expression(&filtered);
        assert_eq!(filter_expr, "none()");
    }
}
