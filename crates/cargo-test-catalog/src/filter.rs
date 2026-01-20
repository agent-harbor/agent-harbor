// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Filter configuration and application for catalog entries.
//!
//! This module provides functionality for filtering catalog entries based on various
//! criteria including tags, package names, target specifications, and origin types.
//! Filters can be combined and use AND semantics - an entry must match all specified
//! filters to be included in the results.
//!
//! # Filter Types
//!
//! - **Tags**: Filter by classification tags. Multiple `--tag` flags use AND semantics,
//!   meaning the test must have ALL specified tags to be included.
//! - **Package**: Filter by package (crate) name. Exact match.
//! - **Target**: Filter by target kind and optionally target name. Format is `kind` or
//!   `kind:name` (e.g., `lib`, `test:integration_tests`).
//! - **Origin**: Filter by where the test entry came from (`rustdoc` or `external_yaml`).
//!
//! # Example
//!
//! ```
//! use cargo_test_catalog::filter::{FilterConfig, apply_filters};
//! use cargo_test_catalog::catalog::{CatalogEntry, Origin, TestAttrs};
//!
//! let entries = vec![
//!     // ... catalog entries ...
//! ];
//!
//! let filter = FilterConfig {
//!     tags: vec!["smoke".to_string()],
//!     package: Some("my_crate".to_string()),
//!     target: None,
//!     origin: None,
//! };
//!
//! let filtered = apply_filters(&entries, &filter);
//! // filtered contains only entries from my_crate with the "smoke" tag
//! ```

use anyhow::{Result, bail};

use crate::catalog::{CatalogEntry, Origin};

/// Configuration for filtering catalog entries.
///
/// Multiple filters are combined with AND semantics - an entry must match all
/// specified filters to be included in the output. Empty/None filters are ignored.
#[derive(Debug, Clone, Default)]
pub struct FilterConfig {
    /// Filter by tags (AND semantics - test must have ALL specified tags).
    ///
    /// Each tag is compared case-sensitively against the entry's tags.
    /// Multiple `--tag` flags result in requiring all tags to be present.
    ///
    /// # Example
    ///
    /// With `--tag smoke --tag regression`, only tests that have BOTH
    /// "smoke" AND "regression" tags will be included.
    pub tags: Vec<String>,

    /// Filter by package name (exact match).
    ///
    /// Only entries from the specified package (crate) will be included.
    pub package: Option<String>,

    /// Filter by target specification.
    ///
    /// The target can be specified as:
    /// - Just the kind: `lib`, `test`, `bin`, etc.
    /// - Kind and name: `test:integration_tests`, `bin:my_app`
    ///
    /// See [`TargetFilter`] for details.
    pub target: Option<TargetFilter>,

    /// Filter by origin type.
    ///
    /// Only entries from the specified origin will be included.
    pub origin: Option<Origin>,
}

impl FilterConfig {
    /// Create a new FilterConfig with no filters applied.
    ///
    /// Returns a configuration that will match all entries.
    pub fn new() -> Self {
        Self::default()
    }

    /// Check if any filters are configured.
    ///
    /// Returns `true` if at least one filter criterion is set.
    ///
    /// # Example
    ///
    /// ```
    /// use cargo_test_catalog::filter::FilterConfig;
    ///
    /// let empty = FilterConfig::new();
    /// assert!(!empty.has_filters());
    ///
    /// let with_tag = FilterConfig {
    ///     tags: vec!["smoke".to_string()],
    ///     ..Default::default()
    /// };
    /// assert!(with_tag.has_filters());
    /// ```
    pub fn has_filters(&self) -> bool {
        !self.tags.is_empty()
            || self.package.is_some()
            || self.target.is_some()
            || self.origin.is_some()
    }

    /// Create a FilterConfig from CLI arguments.
    ///
    /// # Arguments
    ///
    /// * `tags` - Vector of tag strings to filter by.
    /// * `package` - Optional package name to filter by.
    /// * `target` - Optional target specification string (e.g., "test:integration").
    /// * `origin` - Optional origin string ("rustdoc" or "external_yaml").
    ///
    /// # Errors
    ///
    /// Returns an error if:
    /// - The target specification is invalid
    /// - The origin string is not recognized
    ///
    /// # Example
    ///
    /// ```
    /// use cargo_test_catalog::filter::FilterConfig;
    ///
    /// let config = FilterConfig::from_cli_args(
    ///     vec!["smoke".to_string(), "regression".to_string()],
    ///     Some("my_crate".to_string()),
    ///     Some("test:integration".to_string()),
    ///     Some("rustdoc".to_string()),
    /// )?;
    /// # Ok::<(), anyhow::Error>(())
    /// ```
    pub fn from_cli_args(
        tags: Vec<String>,
        package: Option<String>,
        target: Option<String>,
        origin: Option<String>,
    ) -> Result<Self> {
        let target_filter = match target {
            Some(t) => Some(TargetFilter::parse(&t)?),
            None => None,
        };

        let origin_filter = match origin {
            Some(o) => Some(parse_origin(&o)?),
            None => None,
        };

        Ok(Self {
            tags,
            package,
            target: target_filter,
            origin: origin_filter,
        })
    }
}

/// Target filter specification for filtering by target kind and/or name.
///
/// The target can be specified in two formats:
/// - Kind only: `lib`, `test`, `bin`, `bench`, `example`
/// - Kind and name: `test:integration_tests`, `bin:my_app`
///
/// # Examples
///
/// ```
/// use cargo_test_catalog::filter::TargetFilter;
///
/// // Filter by kind only
/// let kind_only = TargetFilter::parse("test")?;
/// assert_eq!(kind_only.kind, "test");
/// assert_eq!(kind_only.name, None);
///
/// // Filter by kind and name
/// let kind_and_name = TargetFilter::parse("test:crypto_vectors")?;
/// assert_eq!(kind_and_name.kind, "test");
/// assert_eq!(kind_and_name.name, Some("crypto_vectors".to_string()));
/// # Ok::<(), anyhow::Error>(())
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TargetFilter {
    /// The target kind (e.g., "lib", "test", "bin").
    pub kind: String,

    /// Optional target name for more specific filtering.
    ///
    /// If `None`, all targets of the specified kind will match.
    pub name: Option<String>,
}

impl TargetFilter {
    /// Parse a target filter specification string.
    ///
    /// # Format
    ///
    /// - `kind` - Match all targets of this kind
    /// - `kind:name` - Match only the target with this kind and name
    ///
    /// # Arguments
    ///
    /// * `spec` - The target specification string.
    ///
    /// # Errors
    ///
    /// Returns an error if the specification is empty or has an invalid format.
    ///
    /// # Example
    ///
    /// ```
    /// use cargo_test_catalog::filter::TargetFilter;
    ///
    /// let tf = TargetFilter::parse("test:integration")?;
    /// assert_eq!(tf.kind, "test");
    /// assert_eq!(tf.name, Some("integration".to_string()));
    /// # Ok::<(), anyhow::Error>(())
    /// ```
    pub fn parse(spec: &str) -> Result<Self> {
        let spec = spec.trim();

        if spec.is_empty() {
            bail!("Target specification cannot be empty");
        }

        // Check if there's a colon separator
        if let Some(colon_pos) = spec.find(':') {
            let kind = &spec[..colon_pos];
            let name = &spec[colon_pos + 1..];

            if kind.is_empty() {
                bail!(
                    "Invalid target specification '{}': kind cannot be empty",
                    spec
                );
            }

            if name.is_empty() {
                bail!(
                    "Invalid target specification '{}': name cannot be empty after ':'",
                    spec
                );
            }

            Ok(Self {
                kind: kind.to_string(),
                name: Some(name.to_string()),
            })
        } else {
            // Kind only
            Ok(Self {
                kind: spec.to_string(),
                name: None,
            })
        }
    }

    /// Check if a catalog entry matches this target filter.
    ///
    /// # Arguments
    ///
    /// * `entry` - The catalog entry to check.
    ///
    /// # Returns
    ///
    /// `true` if the entry matches the target filter, `false` otherwise.
    pub fn matches(&self, entry: &CatalogEntry) -> bool {
        // Check kind match
        if entry.target_kind != self.kind {
            return false;
        }

        // If name is specified, check name match
        match &self.name {
            Some(name) => entry.target_name == *name,
            None => true,
        }
    }
}

/// Parse an origin string into an Origin enum.
///
/// # Accepted Values
///
/// - `"rustdoc"` -> `Origin::Rustdoc`
/// - `"external_yaml"` -> `Origin::ExternalYaml`
///
/// The parsing is case-insensitive.
///
/// # Arguments
///
/// * `s` - The origin string to parse.
///
/// # Errors
///
/// Returns an error if the string is not a recognized origin type.
///
/// # Example
///
/// ```
/// use cargo_test_catalog::filter::parse_origin;
/// use cargo_test_catalog::catalog::Origin;
///
/// assert_eq!(parse_origin("rustdoc")?, Origin::Rustdoc);
/// assert_eq!(parse_origin("EXTERNAL_YAML")?, Origin::ExternalYaml);
/// # Ok::<(), anyhow::Error>(())
/// ```
pub fn parse_origin(s: &str) -> Result<Origin> {
    match s.to_lowercase().as_str() {
        "rustdoc" => Ok(Origin::Rustdoc),
        "external_yaml" => Ok(Origin::ExternalYaml),
        _ => bail!(
            "Unknown origin '{}'. Valid values are: rustdoc, external_yaml",
            s
        ),
    }
}

/// Apply filters to a collection of catalog entries.
///
/// Filters entries based on the provided filter configuration. Multiple filters
/// are combined with AND semantics - an entry must match ALL specified filters
/// to be included in the result.
///
/// If no filters are configured (all fields are empty/None), all entries are returned.
///
/// # Arguments
///
/// * `entries` - The catalog entries to filter.
/// * `config` - The filter configuration specifying which entries to include.
///
/// # Returns
///
/// A new vector containing only the entries that match all specified filters.
///
/// # Example
///
/// ```
/// use cargo_test_catalog::filter::{FilterConfig, apply_filters};
/// use cargo_test_catalog::catalog::{CatalogEntry, Origin, TestAttrs};
///
/// let entries = vec![
///     CatalogEntry {
///         id: "my_crate/lib:my_crate::test_foo".to_string(),
///         id_hash: None,
///         package: "my_crate".to_string(),
///         target_kind: "lib".to_string(),
///         target_name: "my_crate".to_string(),
///         path: "test_foo".to_string(),
///         summary: None,
///         details_markdown: None,
///         tags: vec!["smoke".to_string()],
///         owner: None,
///         ticket: None,
///         timeout: None,
///         attrs: TestAttrs::default(),
///         source: None,
///         origin: Origin::Rustdoc,
///         origin_ref: None,
///     },
/// ];
///
/// let filter = FilterConfig {
///     tags: vec!["smoke".to_string()],
///     ..Default::default()
/// };
///
/// let filtered = apply_filters(&entries, &filter);
/// assert_eq!(filtered.len(), 1);
/// ```
pub fn apply_filters(entries: &[CatalogEntry], config: &FilterConfig) -> Vec<CatalogEntry> {
    // If no filters are configured, return all entries
    if !config.has_filters() {
        return entries.to_vec();
    }

    entries
        .iter()
        .filter(|entry| entry_matches_filter(entry, config))
        .cloned()
        .collect()
}

/// Check if a single entry matches all filter criteria.
///
/// This is an internal function that applies all configured filters with AND semantics.
///
/// # Arguments
///
/// * `entry` - The catalog entry to check.
/// * `config` - The filter configuration.
///
/// # Returns
///
/// `true` if the entry matches all configured filters, `false` otherwise.
fn entry_matches_filter(entry: &CatalogEntry, config: &FilterConfig) -> bool {
    // Check tags (AND semantics - entry must have ALL specified tags)
    // This is the key behavior for M9: --tag is repeatable with AND semantics
    if !config.tags.is_empty() {
        for tag in &config.tags {
            if !entry.tags.contains(tag) {
                return false;
            }
        }
    }

    // Check package (exact match)
    if let Some(ref package) = config.package {
        if entry.package != *package {
            return false;
        }
    }

    // Check target (kind and optionally name)
    if let Some(ref target) = config.target {
        if !target.matches(entry) {
            return false;
        }
    }

    // Check origin
    if let Some(ref origin) = config.origin {
        if entry.origin != *origin {
            return false;
        }
    }

    // All configured filters passed
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::TestAttrs;

    // =========================================================================
    // TargetFilter Parsing Tests
    // =========================================================================

    /// Verifies TargetFilter::parse handles kind-only input.
    #[test]
    fn test_target_filter_parse_kind_only() {
        let tf = TargetFilter::parse("lib").unwrap();
        assert_eq!(tf.kind, "lib");
        assert_eq!(tf.name, None);
    }

    /// Verifies TargetFilter::parse handles kind:name format.
    #[test]
    fn test_target_filter_parse_kind_and_name() {
        let tf = TargetFilter::parse("test:integration_tests").unwrap();
        assert_eq!(tf.kind, "test");
        assert_eq!(tf.name, Some("integration_tests".to_string()));
    }

    /// Verifies TargetFilter::parse trims whitespace.
    #[test]
    fn test_target_filter_parse_with_whitespace() {
        let tf = TargetFilter::parse("  test:crypto_vectors  ").unwrap();
        assert_eq!(tf.kind, "test");
        assert_eq!(tf.name, Some("crypto_vectors".to_string()));
    }

    /// Verifies TargetFilter::parse rejects empty input.
    #[test]
    fn test_target_filter_parse_empty_fails() {
        let result = TargetFilter::parse("");
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("cannot be empty"));
    }

    /// Verifies TargetFilter::parse rejects empty kind.
    #[test]
    fn test_target_filter_parse_empty_kind_fails() {
        let result = TargetFilter::parse(":name");
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("kind cannot be empty"));
    }

    /// Verifies TargetFilter::parse rejects empty name after colon.
    #[test]
    fn test_target_filter_parse_empty_name_fails() {
        let result = TargetFilter::parse("test:");
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("name cannot be empty"));
    }

    // =========================================================================
    // Origin Parsing Tests
    // =========================================================================

    /// Verifies parse_origin handles rustdoc case-insensitively.
    #[test]
    fn test_parse_origin_rustdoc() {
        assert_eq!(parse_origin("rustdoc").unwrap(), Origin::Rustdoc);
        assert_eq!(parse_origin("RUSTDOC").unwrap(), Origin::Rustdoc);
        assert_eq!(parse_origin("Rustdoc").unwrap(), Origin::Rustdoc);
    }

    /// Verifies parse_origin handles external_yaml case-insensitively.
    #[test]
    fn test_parse_origin_external_yaml() {
        assert_eq!(parse_origin("external_yaml").unwrap(), Origin::ExternalYaml);
        assert_eq!(parse_origin("EXTERNAL_YAML").unwrap(), Origin::ExternalYaml);
    }

    /// Verifies parse_origin rejects unknown origin values.
    #[test]
    fn test_parse_origin_invalid() {
        let result = parse_origin("invalid");
        assert!(result.is_err());
        let err = result.unwrap_err().to_string();
        assert!(err.contains("Unknown origin"));
        assert!(err.contains("invalid"));
    }

    // =========================================================================
    // FilterConfig Tests
    // =========================================================================

    /// Verifies FilterConfig::default has no filters.
    #[test]
    fn test_filter_config_default_has_no_filters() {
        let config = FilterConfig::default();
        assert!(!config.has_filters());
    }

    /// Verifies has_filters returns true when tags set.
    #[test]
    fn test_filter_config_with_tags_has_filters() {
        let config = FilterConfig {
            tags: vec!["smoke".to_string()],
            ..Default::default()
        };
        assert!(config.has_filters());
    }

    /// Verifies has_filters returns true when package set.
    #[test]
    fn test_filter_config_with_package_has_filters() {
        let config = FilterConfig {
            package: Some("my_crate".to_string()),
            ..Default::default()
        };
        assert!(config.has_filters());
    }

    /// Verifies from_cli_args parses all filter types correctly.
    #[test]
    fn test_filter_config_from_cli_args() {
        let config = FilterConfig::from_cli_args(
            vec!["smoke".to_string()],
            Some("pkg".to_string()),
            Some("test:integration".to_string()),
            Some("rustdoc".to_string()),
        )
        .unwrap();

        assert_eq!(config.tags, vec!["smoke".to_string()]);
        assert_eq!(config.package, Some("pkg".to_string()));
        assert_eq!(
            config.target,
            Some(TargetFilter {
                kind: "test".to_string(),
                name: Some("integration".to_string())
            })
        );
        assert_eq!(config.origin, Some(Origin::Rustdoc));
    }

    /// Verifies from_cli_args rejects invalid target filter.
    #[test]
    fn test_filter_config_from_cli_args_invalid_target() {
        let result = FilterConfig::from_cli_args(
            vec![],
            None,
            Some("test:".to_string()), // Invalid: empty name after colon
            None,
        );
        assert!(result.is_err());
    }

    /// Verifies from_cli_args rejects invalid origin.
    #[test]
    fn test_filter_config_from_cli_args_invalid_origin() {
        let result = FilterConfig::from_cli_args(vec![], None, None, Some("invalid".to_string()));
        assert!(result.is_err());
    }

    // =========================================================================
    // apply_filters Tests
    // =========================================================================

    fn create_test_entry(
        id: &str,
        package: &str,
        target_kind: &str,
        target_name: &str,
        tags: Vec<&str>,
        origin: Origin,
    ) -> CatalogEntry {
        CatalogEntry {
            id: id.to_string(),
            id_hash: None,
            package: package.to_string(),
            target_kind: target_kind.to_string(),
            target_name: target_name.to_string(),
            path: "test_path".to_string(),
            summary: None,
            details_markdown: None,
            tags: tags.into_iter().map(|t| t.to_string()).collect(),
            owner: None,
            ticket: None,
            timeout: None,
            attrs: TestAttrs::default(),
            source: None,
            origin,
            origin_ref: None,
        }
    }

    /// Verifies apply_filters returns all entries when no filters set.
    #[test]
    fn test_apply_filters_no_filters_returns_all() {
        let entries = vec![
            create_test_entry("1", "pkg_a", "lib", "pkg_a", vec!["smoke"], Origin::Rustdoc),
            create_test_entry(
                "2",
                "pkg_b",
                "test",
                "tests",
                vec!["integration"],
                Origin::Rustdoc,
            ),
        ];

        let config = FilterConfig::default();
        let filtered = apply_filters(&entries, &config);

        assert_eq!(filtered.len(), 2);
    }

    /// Verifies apply_filters selects entries with matching tag.
    #[test]
    fn test_apply_filters_by_single_tag() {
        let entries = vec![
            create_test_entry("1", "pkg", "lib", "pkg", vec!["smoke"], Origin::Rustdoc),
            create_test_entry(
                "2",
                "pkg",
                "lib",
                "pkg",
                vec!["integration"],
                Origin::Rustdoc,
            ),
            create_test_entry(
                "3",
                "pkg",
                "lib",
                "pkg",
                vec!["smoke", "regression"],
                Origin::Rustdoc,
            ),
        ];

        let config = FilterConfig {
            tags: vec!["smoke".to_string()],
            ..Default::default()
        };
        let filtered = apply_filters(&entries, &config);

        assert_eq!(filtered.len(), 2);
        assert!(filtered.iter().all(|e| e.tags.contains(&"smoke".to_string())));
    }

    /// Verifies multiple tags use AND semantics requiring all tags.
    #[test]
    fn test_apply_filters_by_multiple_tags_and_semantics() {
        let entries = vec![
            create_test_entry("1", "pkg", "lib", "pkg", vec!["smoke"], Origin::Rustdoc),
            create_test_entry(
                "2",
                "pkg",
                "lib",
                "pkg",
                vec!["smoke", "regression"],
                Origin::Rustdoc,
            ),
            create_test_entry(
                "3",
                "pkg",
                "lib",
                "pkg",
                vec!["smoke", "regression", "slow"],
                Origin::Rustdoc,
            ),
        ];

        // Filter requires BOTH smoke AND regression
        let config = FilterConfig {
            tags: vec!["smoke".to_string(), "regression".to_string()],
            ..Default::default()
        };
        let filtered = apply_filters(&entries, &config);

        // Only entries 2 and 3 have both tags
        assert_eq!(filtered.len(), 2);
        assert_eq!(filtered[0].id, "2");
        assert_eq!(filtered[1].id, "3");
    }

    /// Verifies apply_filters by package matches exactly.
    #[test]
    fn test_apply_filters_by_package() {
        let entries = vec![
            create_test_entry("1", "pkg_a", "lib", "pkg_a", vec![], Origin::Rustdoc),
            create_test_entry("2", "pkg_b", "lib", "pkg_b", vec![], Origin::Rustdoc),
            create_test_entry("3", "pkg_a", "lib", "pkg_a", vec![], Origin::Rustdoc),
        ];

        let config = FilterConfig {
            package: Some("pkg_a".to_string()),
            ..Default::default()
        };
        let filtered = apply_filters(&entries, &config);

        assert_eq!(filtered.len(), 2);
        assert!(filtered.iter().all(|e| e.package == "pkg_a"));
    }

    /// Verifies apply_filters by target kind matches all with that kind.
    #[test]
    fn test_apply_filters_by_target_kind_only() {
        let entries = vec![
            create_test_entry("1", "pkg", "lib", "pkg", vec![], Origin::Rustdoc),
            create_test_entry("2", "pkg", "test", "tests", vec![], Origin::Rustdoc),
            create_test_entry("3", "pkg", "test", "integration", vec![], Origin::Rustdoc),
        ];

        let config = FilterConfig {
            target: Some(TargetFilter {
                kind: "test".to_string(),
                name: None,
            }),
            ..Default::default()
        };
        let filtered = apply_filters(&entries, &config);

        assert_eq!(filtered.len(), 2);
        assert!(filtered.iter().all(|e| e.target_kind == "test"));
    }

    /// Verifies apply_filters by target kind and name.
    #[test]
    fn test_apply_filters_by_target_kind_and_name() {
        let entries = vec![
            create_test_entry("1", "pkg", "lib", "pkg", vec![], Origin::Rustdoc),
            create_test_entry("2", "pkg", "test", "tests", vec![], Origin::Rustdoc),
            create_test_entry("3", "pkg", "test", "integration", vec![], Origin::Rustdoc),
        ];

        let config = FilterConfig {
            target: Some(TargetFilter {
                kind: "test".to_string(),
                name: Some("integration".to_string()),
            }),
            ..Default::default()
        };
        let filtered = apply_filters(&entries, &config);

        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0].id, "3");
    }

    /// Verifies apply_filters by origin matches exactly.
    #[test]
    fn test_apply_filters_by_origin() {
        let entries = vec![
            create_test_entry("1", "pkg", "lib", "pkg", vec![], Origin::Rustdoc),
            create_test_entry("2", "pkg", "lib", "pkg", vec![], Origin::ExternalYaml),
            create_test_entry("3", "pkg", "lib", "pkg", vec![], Origin::Rustdoc),
        ];

        let config = FilterConfig {
            origin: Some(Origin::Rustdoc),
            ..Default::default()
        };
        let filtered = apply_filters(&entries, &config);

        assert_eq!(filtered.len(), 2);
        assert!(filtered.iter().all(|e| e.origin == Origin::Rustdoc));
    }

    /// Verifies combined filters use AND semantics.
    #[test]
    fn test_apply_filters_combined_and_semantics() {
        let entries = vec![
            create_test_entry("1", "pkg_a", "lib", "pkg_a", vec!["smoke"], Origin::Rustdoc),
            create_test_entry(
                "2",
                "pkg_a",
                "test",
                "tests",
                vec!["smoke"],
                Origin::Rustdoc,
            ),
            create_test_entry("3", "pkg_b", "lib", "pkg_b", vec!["smoke"], Origin::Rustdoc),
            create_test_entry(
                "4",
                "pkg_a",
                "lib",
                "pkg_a",
                vec!["integration"],
                Origin::Rustdoc,
            ),
        ];

        // Filter: package=pkg_a AND tag=smoke
        let config = FilterConfig {
            tags: vec!["smoke".to_string()],
            package: Some("pkg_a".to_string()),
            ..Default::default()
        };
        let filtered = apply_filters(&entries, &config);

        // Only entries 1 and 2 match both criteria
        assert_eq!(filtered.len(), 2);
        assert!(filtered.iter().all(|e| e.package == "pkg_a"));
        assert!(filtered.iter().all(|e| e.tags.contains(&"smoke".to_string())));
    }

    /// Verifies apply_filters with all criteria specified.
    #[test]
    fn test_apply_filters_all_criteria() {
        let entries = vec![
            create_test_entry("1", "pkg", "lib", "pkg", vec!["smoke"], Origin::Rustdoc),
            create_test_entry("2", "pkg", "test", "tests", vec!["smoke"], Origin::Rustdoc),
            create_test_entry(
                "3",
                "pkg",
                "lib",
                "pkg",
                vec!["smoke"],
                Origin::ExternalYaml,
            ),
            create_test_entry(
                "4",
                "pkg",
                "lib",
                "pkg",
                vec!["integration"],
                Origin::Rustdoc,
            ),
            create_test_entry("5", "other", "lib", "other", vec!["smoke"], Origin::Rustdoc),
        ];

        // Filter: package=pkg AND target=lib AND tag=smoke AND origin=rustdoc
        let config = FilterConfig {
            tags: vec!["smoke".to_string()],
            package: Some("pkg".to_string()),
            target: Some(TargetFilter {
                kind: "lib".to_string(),
                name: None,
            }),
            origin: Some(Origin::Rustdoc),
        };
        let filtered = apply_filters(&entries, &config);

        // Only entry 1 matches all criteria
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0].id, "1");
    }

    /// Verifies apply_filters returns empty when no matches.
    #[test]
    fn test_apply_filters_no_matches_returns_empty() {
        let entries = vec![
            create_test_entry("1", "pkg", "lib", "pkg", vec!["smoke"], Origin::Rustdoc),
            create_test_entry(
                "2",
                "pkg",
                "lib",
                "pkg",
                vec!["integration"],
                Origin::Rustdoc,
            ),
        ];

        let config = FilterConfig {
            tags: vec!["nonexistent_tag".to_string()],
            ..Default::default()
        };
        let filtered = apply_filters(&entries, &config);

        assert!(filtered.is_empty());
    }

    // =========================================================================
    // TargetFilter.matches Tests
    // =========================================================================

    /// Verifies TargetFilter.matches checks kind only when no name.
    #[test]
    fn test_target_filter_matches_kind_only() {
        let filter = TargetFilter {
            kind: "test".to_string(),
            name: None,
        };

        let entry1 = create_test_entry("1", "pkg", "test", "tests", vec![], Origin::Rustdoc);
        let entry2 = create_test_entry("2", "pkg", "test", "integration", vec![], Origin::Rustdoc);
        let entry3 = create_test_entry("3", "pkg", "lib", "pkg", vec![], Origin::Rustdoc);

        assert!(filter.matches(&entry1));
        assert!(filter.matches(&entry2));
        assert!(!filter.matches(&entry3));
    }

    /// Verifies TargetFilter.matches checks both kind and name.
    #[test]
    fn test_target_filter_matches_kind_and_name() {
        let filter = TargetFilter {
            kind: "test".to_string(),
            name: Some("integration".to_string()),
        };

        let entry1 = create_test_entry("1", "pkg", "test", "tests", vec![], Origin::Rustdoc);
        let entry2 = create_test_entry("2", "pkg", "test", "integration", vec![], Origin::Rustdoc);
        let entry3 = create_test_entry("3", "pkg", "lib", "pkg", vec![], Origin::Rustdoc);

        assert!(!filter.matches(&entry1));
        assert!(filter.matches(&entry2));
        assert!(!filter.matches(&entry3));
    }
}
