// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Export command implementation for generating the test catalog.
//!
//! This module provides the core functionality for the `export` subcommand, which:
//!
//! 1. Discovers tests from Rust source files (default) or rustdoc JSON
//! 2. Converts discovered tests to catalog entries
//! 3. Serializes the catalog to the requested format (JSON or text)
//! 4. Writes to the specified output (file or stdout)
//!
//! # Discovery Methods
//!
//! The export command supports two discovery methods:
//!
//! - **source** (default): Parses Rust source files directly using `syn`.
//!   This is fast, works offline, and doesn't require nightly Rust.
//! - **rustdoc**: Uses pre-generated rustdoc JSON files from `target/doc/`.
//!   Requires running `cargo test-catalog build` first (deprecated).
//!
//! # Output Formats
//!
//! ## JSON Format (default)
//!
//! The catalog is serialized as pretty-printed JSON with 2-space indentation.
//! The output includes:
//!
//! - `version`: Schema version for forward compatibility (currently 1)
//! - `generated_at`: ISO 8601 timestamp of when the catalog was generated
//! - `toolchain`: Optional Rust toolchain information
//! - `entries`: Array of test entries with metadata
//!
//! ## Text Format
//!
//! Plain text output with one test per line, suitable for shell processing.
//! Each line contains the test ID followed by its summary (if available).
//!
//! # Example
//!
//! ```no_run
//! use std::path::PathBuf;
//! use cargo_test_catalog::export::{ExportConfig, execute_export};
//! use cargo_test_catalog::catalog::ToolchainInfo;
//! use cargo_test_catalog::filter::FilterConfig;
//!
//! let config = ExportConfig {
//!     workspace_path: Some(PathBuf::from("/path/to/workspace")),
//!     output_path: Some(PathBuf::from("catalog.json")),
//!     format: "json".to_string(),
//!     toolchain: None,
//!     filter_config: FilterConfig::default(),
//!     yaml_path: None,
//! };
//!
//! let result = execute_export(&config)?;
//! println!("Exported {} entries", result.entry_count);
//! # Ok::<(), anyhow::Error>(())
//! ```

use std::collections::HashSet;
use std::fs::File;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};

use crate::catalog::{Catalog, CatalogEntry, ToolchainInfo};
use crate::filter::{FilterConfig, apply_filters};
use crate::list::DiscoveryMethod;
use crate::parse::{ParsedCrate, parse_all_workspace_json};
use crate::rust_discovery::discover_catalog_entries_from_source;
use crate::test_discovery::find_all_tests;
use crate::yaml::{DiscoveryConfig, discover_yaml_tests};

/// Configuration for the export command.
///
/// This struct contains all the parameters needed to execute the export
/// operation, including the workspace path, output destination, and format.
#[derive(Debug, Clone)]
pub struct ExportConfig {
    /// Path to the workspace root.
    ///
    /// If `None`, the current working directory is used.
    pub workspace_path: Option<PathBuf>,

    /// Path where the catalog should be written.
    ///
    /// If `None`, the catalog is written to stdout.
    pub output_path: Option<PathBuf>,

    /// Output format: "json" (default) or "text".
    ///
    /// - `json`: Full catalog with metadata as pretty-printed JSON
    /// - `text`: Plain text with one test per line (ID and summary)
    pub format: String,

    /// Toolchain information to include in the catalog.
    ///
    /// If provided, this information is included in the catalog
    /// for reproducibility and debugging purposes.
    pub toolchain: Option<ToolchainInfo>,

    /// Filter configuration for filtering catalog entries.
    ///
    /// When filters are specified, only entries matching all filter criteria
    /// will be included in the exported catalog. Filters use AND semantics.
    pub filter_config: FilterConfig,

    /// Path to discover external YAML test definitions.
    ///
    /// If provided, YAML test definition files will be discovered from this
    /// directory (using default glob patterns `**/*.yml` and `**/*.yaml`)
    /// and merged into the catalog. YAML tests have IDs prefixed with `ext/`
    /// to avoid collisions with source-discovered tests.
    ///
    /// If `None`, only source-discovered tests are included in the catalog.
    pub yaml_path: Option<PathBuf>,

    /// Test discovery method.
    ///
    /// Determines how tests are discovered in the workspace:
    /// - `Source` (default): Parse Rust source files directly
    /// - `Rustdoc`: Use pre-generated rustdoc JSON files (deprecated)
    /// - `Auto`: Try source first, fall back to rustdoc
    pub discovery: DiscoveryMethod,
}

impl Default for ExportConfig {
    fn default() -> Self {
        Self {
            workspace_path: None,
            output_path: None,
            format: "json".to_string(),
            toolchain: None,
            filter_config: FilterConfig::default(),
            yaml_path: None,
            discovery: DiscoveryMethod::default(),
        }
    }
}

impl ExportConfig {
    /// Create a new ExportConfig with the specified parameters.
    pub fn new(
        workspace_path: Option<PathBuf>,
        output_path: Option<PathBuf>,
        format: String,
        toolchain: Option<ToolchainInfo>,
    ) -> Self {
        Self {
            workspace_path,
            output_path,
            format,
            toolchain,
            filter_config: FilterConfig::default(),
            yaml_path: None,
            discovery: DiscoveryMethod::default(),
        }
    }

    /// Create a new ExportConfig with the specified parameters and filter configuration.
    ///
    /// # Arguments
    ///
    /// * `workspace_path` - Optional path to the workspace root.
    /// * `output_path` - Optional path for the output file (None = stdout).
    /// * `format` - Output format (currently only "json" is supported).
    /// * `toolchain` - Optional toolchain information.
    /// * `filter_config` - Filter configuration for filtering catalog entries.
    pub fn new_with_filters(
        workspace_path: Option<PathBuf>,
        output_path: Option<PathBuf>,
        format: String,
        toolchain: Option<ToolchainInfo>,
        filter_config: FilterConfig,
    ) -> Self {
        Self {
            workspace_path,
            output_path,
            format,
            toolchain,
            filter_config,
            yaml_path: None,
            discovery: DiscoveryMethod::default(),
        }
    }

    /// Create a new ExportConfig with YAML path for external test definitions.
    ///
    /// # Arguments
    ///
    /// * `workspace_path` - Optional path to the workspace root.
    /// * `output_path` - Optional path for the output file (None = stdout).
    /// * `format` - Output format (currently only "json" is supported).
    /// * `toolchain` - Optional toolchain information.
    /// * `filter_config` - Filter configuration for filtering catalog entries.
    /// * `yaml_path` - Optional path to discover external YAML test definitions.
    pub fn new_with_yaml(
        workspace_path: Option<PathBuf>,
        output_path: Option<PathBuf>,
        format: String,
        toolchain: Option<ToolchainInfo>,
        filter_config: FilterConfig,
        yaml_path: Option<PathBuf>,
    ) -> Self {
        Self {
            workspace_path,
            output_path,
            format,
            toolchain,
            filter_config,
            yaml_path,
            discovery: DiscoveryMethod::default(),
        }
    }

    /// Create a new ExportConfig with all options including discovery method.
    ///
    /// # Arguments
    ///
    /// * `workspace_path` - Optional path to the workspace root.
    /// * `output_path` - Optional path for the output file (None = stdout).
    /// * `format` - Output format ("json" or "text").
    /// * `toolchain` - Optional toolchain information.
    /// * `filter_config` - Filter configuration for filtering catalog entries.
    /// * `yaml_path` - Optional path to discover external YAML test definitions.
    /// * `discovery` - Test discovery method (source, rustdoc, auto).
    pub fn new_with_discovery(
        workspace_path: Option<PathBuf>,
        output_path: Option<PathBuf>,
        format: String,
        toolchain: Option<ToolchainInfo>,
        filter_config: FilterConfig,
        yaml_path: Option<PathBuf>,
        discovery: DiscoveryMethod,
    ) -> Self {
        Self {
            workspace_path,
            output_path,
            format,
            toolchain,
            filter_config,
            yaml_path,
            discovery,
        }
    }

    /// Get the effective workspace path (defaults to current directory).
    ///
    /// # Errors
    ///
    /// Returns an error if the path cannot be resolved (e.g., doesn't exist
    /// or permission denied).
    pub fn effective_workspace_path(&self) -> Result<PathBuf> {
        match &self.workspace_path {
            Some(path) => {
                let canonical = std::fs::canonicalize(path).with_context(|| {
                    format!("Failed to resolve workspace path: {}", path.display())
                })?;
                Ok(canonical)
            }
            None => std::env::current_dir().context("Failed to get current directory"),
        }
    }
}

/// Result of the export operation.
///
/// This struct contains information about the completed export operation,
/// including the number of entries exported and the output location.
#[derive(Debug, Clone)]
pub struct ExportResult {
    /// Number of catalog entries exported.
    ///
    /// This is the total number of test functions discovered across all
    /// crates in the workspace.
    pub entry_count: usize,

    /// Path where the catalog was written.
    ///
    /// This is `None` if the catalog was written to stdout.
    pub output_path: Option<PathBuf>,

    /// Number of crates processed.
    ///
    /// This is the number of rustdoc JSON files that were successfully parsed.
    pub crates_processed: usize,
}

/// Execute the export command to generate the test catalog.
///
/// This is the main entry point for the export functionality. It:
///
/// 1. Resolves the workspace path
/// 2. Discovers tests using the configured method (source or rustdoc)
/// 3. Converts tests to catalog entries
/// 4. Creates a catalog with metadata
/// 5. Serializes to the requested format
/// 6. Writes to the specified output
///
/// # Arguments
///
/// * `config` - Configuration for the export operation.
///
/// # Returns
///
/// An `ExportResult` containing information about the completed operation.
///
/// # Errors
///
/// Returns an error if:
/// - The workspace path cannot be resolved
/// - The output format is not supported
/// - Test discovery fails
/// - The output file cannot be written
///
/// # Example
///
/// ```no_run
/// use cargo_test_catalog::export::{ExportConfig, execute_export};
///
/// let config = ExportConfig::default();
/// let result = execute_export(&config)?;
/// println!("Exported {} test entries from {} crates",
///     result.entry_count, result.crates_processed);
/// # Ok::<(), anyhow::Error>(())
/// ```
pub fn execute_export(config: &ExportConfig) -> Result<ExportResult> {
    // Step 1: Validate the format
    let format = config.format.to_lowercase();
    if format != "json" && format != "text" {
        bail!(
            "Unsupported output format: '{}'. Supported formats: json, text",
            config.format
        );
    }

    // Step 2: Resolve the workspace path
    let workspace_path = config.effective_workspace_path()?;

    // Step 3: Discover tests based on the configured method
    let (discovered_entries, crates_processed) = match config.discovery {
        DiscoveryMethod::Source => {
            let entries = discover_catalog_entries_from_source(&workspace_path)?;
            (entries, 0) // Source discovery doesn't track crates separately
        }
        DiscoveryMethod::Rustdoc => {
            let parsed_crates = parse_all_workspace_json(&workspace_path)?;
            if parsed_crates.is_empty() && config.yaml_path.is_none() {
                eprintln!(
                    "Warning: No rustdoc JSON files found in {}/target/doc/",
                    workspace_path.display()
                );
                eprintln!("Note: rustdoc discovery is deprecated. Use --discovery source instead.");
            }
            let entries = extract_catalog_entries(&parsed_crates)?;
            let crates = parsed_crates.len();
            (entries, crates)
        }
        DiscoveryMethod::Auto => {
            // Try source first, fall back to rustdoc if no tests found
            let source_entries = discover_catalog_entries_from_source(&workspace_path)?;
            if source_entries.is_empty() {
                let parsed_crates = parse_all_workspace_json(&workspace_path)?;
                let entries = extract_catalog_entries(&parsed_crates)?;
                let crates = parsed_crates.len();
                (entries, crates)
            } else {
                (source_entries, 0)
            }
        }
    };

    // Step 4: Discover and extract YAML tests if yaml_path is configured
    let yaml_entries = if let Some(yaml_path) = &config.yaml_path {
        extract_yaml_catalog_entries(yaml_path)?
    } else {
        Vec::new()
    };

    // Step 5: Merge entries and validate ID uniqueness
    let all_entries = merge_catalog_entries(discovered_entries, yaml_entries)?;

    // Step 6: Apply filters to entries
    let entries = apply_filters(&all_entries, &config.filter_config);

    // Step 7: Create the catalog
    let catalog = Catalog::new_with_entries(entries, config.toolchain.clone());

    // Step 8: Serialize to the requested format
    let output = if format == "text" {
        serialize_catalog_text(&catalog)
    } else {
        serialize_catalog(&catalog)?
    };

    // Step 9: Write to output
    let output_path = write_output(&output, &config.output_path)?;

    Ok(ExportResult {
        entry_count: catalog.len(),
        output_path,
        crates_processed,
    })
}

/// Extract catalog entries from parsed crates.
///
/// This function iterates over all parsed crates, discovers test functions
/// in each, and converts them to catalog entries. The package name and
/// target information are inferred from the rustdoc JSON data.
///
/// # Arguments
///
/// * `parsed_crates` - Vector of parsed crates from rustdoc JSON files.
///
/// # Returns
///
/// A vector of `CatalogEntry` structs representing all discovered tests.
///
/// # Note
///
/// This function is also used by the `list` module for consistency.
pub fn extract_catalog_entries(parsed_crates: &[ParsedCrate]) -> Result<Vec<CatalogEntry>> {
    let mut entries = Vec::new();

    for parsed in parsed_crates {
        // Extract the crate/package name from the JSON
        // The root item's name is the crate name
        let package_name = extract_package_name(&parsed.krate);

        // Infer target kind and name from the JSON file name
        // The file is typically named <crate_name>.json
        let (target_kind, target_name) = infer_target_info(&parsed.path, &package_name);

        // Find all test functions in this crate
        let tests = find_all_tests(&parsed.krate);

        // Convert each test to a catalog entry
        for test in tests {
            let mut entry =
                CatalogEntry::from_test_function(test, &package_name, &target_kind, &target_name);
            // Compute and populate the id_hash for deterministic sharding
            entry.id_hash = Some(entry.compute_id_hash());
            entries.push(entry);
        }
    }

    // Sort entries by ID for consistent, deterministic output
    entries.sort_by(|a, b| a.id.cmp(&b.id));

    Ok(entries)
}

/// Extract catalog entries from external YAML test definitions.
///
/// This function discovers YAML test definition files from the specified path
/// and converts them to catalog entries. YAML tests have IDs prefixed with
/// `ext/` to avoid collisions with rustdoc-discovered tests.
///
/// # Arguments
///
/// * `yaml_path` - Path to the directory containing YAML test definitions.
///
/// # Returns
///
/// A vector of `CatalogEntry` structs representing external tests.
///
/// # Errors
///
/// Returns an error if YAML discovery or parsing fails.
pub fn extract_yaml_catalog_entries(yaml_path: &Path) -> Result<Vec<CatalogEntry>> {
    // Configure discovery with the provided path
    let config = DiscoveryConfig::with_search_root(yaml_path.to_path_buf());

    // Discover and parse YAML test files
    let discovery_result = discover_yaml_tests(&config).map_err(|e| {
        anyhow::anyhow!(
            "Failed to discover YAML tests from {}: {}",
            yaml_path.display(),
            e
        )
    })?;

    // Print warnings if any
    for warning in &discovery_result.warnings {
        eprintln!("Warning (YAML): {}", warning);
    }

    // Convert external test definitions to catalog entries
    let mut entries = Vec::new();
    for test in &discovery_result.tests {
        // Get the YAML file path from the test sources
        let yaml_file = discovery_result
            .test_sources
            .get(&test.id)
            .cloned()
            .unwrap_or_else(|| yaml_path.to_path_buf());

        let mut entry = CatalogEntry::from_external_test(test, &yaml_file);
        // Compute and populate the id_hash for deterministic sharding
        entry.id_hash = Some(entry.compute_id_hash());
        entries.push(entry);
    }

    // Sort entries by ID for consistent output
    entries.sort_by(|a, b| a.id.cmp(&b.id));

    Ok(entries)
}

/// Merge rustdoc and YAML catalog entries, validating ID uniqueness.
///
/// This function combines entries from both sources while ensuring no ID
/// collisions exist. YAML test IDs are already prefixed with `ext/` by
/// `CatalogEntry::from_external_test`, which should prevent collisions
/// with rustdoc IDs that follow the `{package}/{target_kind}:{target_name}::{path}`
/// format. However, this function performs an explicit check as a safety measure.
///
/// # Arguments
///
/// * `rustdoc_entries` - Entries discovered from rustdoc JSON.
/// * `yaml_entries` - Entries from external YAML test definitions.
///
/// # Returns
///
/// A merged vector of all entries, sorted by ID.
///
/// # Errors
///
/// Returns an error if duplicate IDs are found across the two sources.
pub fn merge_catalog_entries(
    rustdoc_entries: Vec<CatalogEntry>,
    yaml_entries: Vec<CatalogEntry>,
) -> Result<Vec<CatalogEntry>> {
    // Collect all IDs to check for duplicates
    let mut seen_ids: HashSet<String> = HashSet::new();
    let mut duplicate_ids: Vec<String> = Vec::new();

    // Check rustdoc entries
    for entry in &rustdoc_entries {
        if !seen_ids.insert(entry.id.clone()) {
            duplicate_ids.push(entry.id.clone());
        }
    }

    // Check YAML entries against seen IDs
    for entry in &yaml_entries {
        if !seen_ids.insert(entry.id.clone()) {
            duplicate_ids.push(entry.id.clone());
        }
    }

    // Report any duplicates
    if !duplicate_ids.is_empty() {
        bail!(
            "Duplicate test IDs found across rustdoc and YAML sources: {}",
            duplicate_ids.join(", ")
        );
    }

    // Merge and sort entries
    let mut all_entries = rustdoc_entries;
    all_entries.extend(yaml_entries);
    all_entries.sort_by(|a, b| a.id.cmp(&b.id));

    Ok(all_entries)
}

/// Extract the package name from a parsed crate.
///
/// The package name is determined from the root module's name in the
/// rustdoc JSON. If the root module doesn't have a name (which shouldn't
/// happen for valid crates), we fall back to "unknown".
///
/// # Arguments
///
/// * `krate` - The parsed rustdoc crate structure.
///
/// # Returns
///
/// The package (crate) name as a string.
fn extract_package_name(krate: &rustdoc_types::Crate) -> String {
    // Get the root item and extract its name
    if let Some(root_item) = krate.index.get(&krate.root) {
        if let Some(name) = &root_item.name {
            return name.clone();
        }
    }

    // Fallback to "unknown" if we can't determine the crate name
    // This shouldn't happen with valid rustdoc JSON
    "unknown".to_string()
}

/// Infer target kind and name from the JSON file path.
///
/// For rustdoc JSON generated with `--tests`, the files are typically
/// named `<crate_name>.json`. We infer:
///
/// - `target_kind`: "lib" (default assumption, as most tests are in lib targets)
/// - `target_name`: The crate name (from the file stem or provided package name)
///
/// # Arguments
///
/// * `json_path` - Path to the rustdoc JSON file.
/// * `package_name` - The package name extracted from the crate.
///
/// # Returns
///
/// A tuple of (target_kind, target_name).
///
/// # Note
///
/// This is a heuristic approach. In the future, we may want to parse
/// additional metadata from cargo or the JSON to determine the exact
/// target kind (lib, test, bin, etc.).
fn infer_target_info(json_path: &std::path::Path, package_name: &str) -> (String, String) {
    // Try to get the file stem (filename without extension)
    let file_stem = json_path
        .file_stem()
        .and_then(|s| s.to_str())
        .map(|s| s.to_string())
        .unwrap_or_else(|| package_name.to_string());

    // For now, assume "lib" target kind since we're documenting test targets
    // The file stem becomes the target name
    // In rustdoc JSON, the crate name uses underscores even if the package
    // name uses hyphens, so we use the file stem as the target name
    ("lib".to_string(), file_stem)
}

/// Serialize the catalog to pretty-printed JSON.
///
/// Uses 2-space indentation for readability while keeping the output
/// reasonably compact.
///
/// # Arguments
///
/// * `catalog` - The catalog to serialize.
///
/// # Returns
///
/// The JSON string representation of the catalog.
///
/// # Errors
///
/// Returns an error if serialization fails (which shouldn't happen
/// for valid catalog data).
fn serialize_catalog(catalog: &Catalog) -> Result<String> {
    serde_json::to_string_pretty(catalog).context("Failed to serialize catalog to JSON")
}

/// Serialize the catalog to plain text format.
///
/// Each test is output on a single line with the format:
/// `<id>\t<summary>` (or just `<id>` if no summary is available).
///
/// This format is suitable for shell processing with tools like grep, awk, cut.
///
/// # Arguments
///
/// * `catalog` - The catalog to serialize.
///
/// # Returns
///
/// The plain text representation of the catalog.
fn serialize_catalog_text(catalog: &Catalog) -> String {
    catalog
        .entries
        .iter()
        .map(|entry| {
            if let Some(summary) = &entry.summary {
                format!("{}\t{}", entry.id, summary)
            } else {
                entry.id.clone()
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Write the JSON output to the specified destination.
///
/// If an output path is provided, writes to that file. Otherwise,
/// writes to stdout.
///
/// # Arguments
///
/// * `json` - The JSON string to write.
/// * `output_path` - Optional path to write to (None = stdout).
///
/// # Returns
///
/// The output path if written to a file, or None if written to stdout.
///
/// # Errors
///
/// Returns an error if the file cannot be created or written to.
fn write_output(json: &str, output_path: &Option<PathBuf>) -> Result<Option<PathBuf>> {
    match output_path {
        Some(path) => {
            let mut file = File::create(path)
                .with_context(|| format!("Failed to create output file: {}", path.display()))?;

            file.write_all(json.as_bytes())
                .with_context(|| format!("Failed to write to output file: {}", path.display()))?;

            // Add a trailing newline for better compatibility
            file.write_all(b"\n").with_context(|| {
                format!("Failed to write newline to output file: {}", path.display())
            })?;

            Ok(Some(path.clone()))
        }
        None => {
            // Write to stdout
            let stdout = io::stdout();
            let mut handle = stdout.lock();

            handle.write_all(json.as_bytes()).context("Failed to write to stdout")?;

            handle.write_all(b"\n").context("Failed to write newline to stdout")?;

            Ok(None)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::TempDir;

    /// Verifies ExportConfig::default has None paths and json format.
    #[test]
    fn test_export_config_default() {
        let config = ExportConfig::default();
        assert!(config.workspace_path.is_none());
        assert!(config.output_path.is_none());
        assert_eq!(config.format, "json");
        assert!(config.toolchain.is_none());
    }

    /// Verifies ExportConfig::new sets all fields correctly.
    #[test]
    fn test_export_config_new() {
        let config = ExportConfig::new(
            Some(PathBuf::from("/tmp/test")),
            Some(PathBuf::from("output.json")),
            "json".to_string(),
            Some(ToolchainInfo {
                channel: "nightly".to_string(),
                rustc_version: Some("1.77.0".to_string()),
            }),
        );

        assert_eq!(config.workspace_path, Some(PathBuf::from("/tmp/test")));
        assert_eq!(config.output_path, Some(PathBuf::from("output.json")));
        assert_eq!(config.format, "json");
        assert!(config.toolchain.is_some());
    }

    /// Verifies effective_workspace_path uses current directory when None.
    #[test]
    fn test_effective_workspace_path_uses_current_dir_when_none() {
        let config = ExportConfig::default();
        let result = config.effective_workspace_path();
        assert!(result.is_ok());
        let path = result.unwrap();
        assert!(path.is_absolute());
    }

    /// Verifies effective_workspace_path returns error for invalid path.
    #[test]
    fn test_effective_workspace_path_with_invalid_path() {
        let config = ExportConfig {
            workspace_path: Some(PathBuf::from("/nonexistent/path/12345")),
            ..Default::default()
        };
        let result = config.effective_workspace_path();
        assert!(result.is_err());
        let err = result.unwrap_err();
        assert!(err.to_string().contains("Failed to resolve workspace path"));
    }

    /// Verifies unsupported format returns error with format name.
    #[test]
    fn test_unsupported_format_error() {
        let tmp = TempDir::new().unwrap();
        let config = ExportConfig {
            workspace_path: Some(tmp.path().to_path_buf()),
            format: "yaml".to_string(),
            ..Default::default()
        };

        let result = execute_export(&config);
        assert!(result.is_err());
        let err = result.unwrap_err();
        assert!(err.to_string().contains("Unsupported output format"));
        assert!(err.to_string().contains("yaml"));
    }

    /// Verifies serialize_catalog produces valid JSON for empty catalog.
    #[test]
    fn test_serialize_catalog_empty() {
        let catalog = Catalog::new();
        let json = serialize_catalog(&catalog).unwrap();

        // Verify it's valid JSON
        let parsed: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert!(parsed.get("version").is_some());
        assert!(parsed.get("generated_at").is_some());
        assert!(parsed.get("entries").is_some());
        assert!(parsed["entries"].as_array().unwrap().is_empty());
    }

    /// Verifies write_output creates file with correct content.
    #[test]
    fn test_write_output_to_file() {
        let tmp = TempDir::new().unwrap();
        let output_path = tmp.path().join("output.json");

        let json = r#"{"test": true}"#;
        let result = write_output(json, &Some(output_path.clone()));

        assert!(result.is_ok());
        assert_eq!(result.unwrap(), Some(output_path.clone()));

        // Verify the file was created with correct content
        let content = fs::read_to_string(&output_path).unwrap();
        assert_eq!(content.trim(), json);
    }

    /// Verifies infer_target_info returns lib kind for standard crate.
    #[test]
    fn test_infer_target_info() {
        let path = PathBuf::from("/some/path/my_crate.json");
        let (kind, name) = infer_target_info(&path, "my_crate");
        assert_eq!(kind, "lib");
        assert_eq!(name, "my_crate");
    }

    /// Verifies infer_target_info handles hyphen-to-underscore conversion.
    #[test]
    fn test_infer_target_info_with_hyphens() {
        // When package has hyphens, the JSON file uses underscores
        let path = PathBuf::from("/some/path/my_crate.json");
        let (kind, name) = infer_target_info(&path, "my-crate");
        assert_eq!(kind, "lib");
        assert_eq!(name, "my_crate"); // Uses file stem, not package name
    }

    /// Verifies export produces empty catalog for workspace without tests.
    #[test]
    fn test_export_empty_workspace() {
        let tmp = TempDir::new().unwrap();

        // Create empty target/doc directory
        fs::create_dir_all(tmp.path().join("target").join("doc")).unwrap();

        let output_path = tmp.path().join("catalog.json");
        let config = ExportConfig {
            workspace_path: Some(tmp.path().to_path_buf()),
            output_path: Some(output_path.clone()),
            format: "json".to_string(),
            toolchain: None,
            filter_config: FilterConfig::default(),
            yaml_path: None,
            discovery: DiscoveryMethod::Rustdoc,
        };

        let result = execute_export(&config);
        assert!(result.is_ok());

        let export_result = result.unwrap();
        assert_eq!(export_result.entry_count, 0);
        assert_eq!(export_result.crates_processed, 0);

        // Verify the output file exists and contains valid JSON
        let content = fs::read_to_string(&output_path).unwrap();
        let parsed: Catalog = serde_json::from_str(&content).unwrap();
        assert!(parsed.entries.is_empty());
        assert_eq!(parsed.version, 1);
    }

    // =========================================================================
    // Unified Catalog Model Tests (M19)
    // =========================================================================

    /// Verifies merging empty entry lists returns empty result.
    #[test]
    fn test_merge_catalog_entries_empty_lists() {
        let result = merge_catalog_entries(vec![], vec![]);
        assert!(result.is_ok());
        assert!(result.unwrap().is_empty());
    }

    /// Verifies merging rustdoc-only entries preserves and sorts them.
    #[test]
    fn test_merge_catalog_entries_rustdoc_only() {
        use crate::catalog::{Origin, TestAttrs};

        let rustdoc_entries = vec![
            CatalogEntry {
                id: "pkg/lib:pkg::test_a".to_string(),
                id_hash: None,
                package: "pkg".to_string(),
                target_kind: "lib".to_string(),
                target_name: "pkg".to_string(),
                path: "test_a".to_string(),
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
            },
            CatalogEntry {
                id: "pkg/lib:pkg::test_b".to_string(),
                id_hash: None,
                package: "pkg".to_string(),
                target_kind: "lib".to_string(),
                target_name: "pkg".to_string(),
                path: "test_b".to_string(),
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
            },
        ];

        let result = merge_catalog_entries(rustdoc_entries, vec![]);
        assert!(result.is_ok());
        let entries = result.unwrap();
        assert_eq!(entries.len(), 2);
        // Should be sorted by ID
        assert_eq!(entries[0].id, "pkg/lib:pkg::test_a");
        assert_eq!(entries[1].id, "pkg/lib:pkg::test_b");
    }

    /// Verifies merging yaml-only entries preserves origin.
    #[test]
    fn test_merge_catalog_entries_yaml_only() {
        use crate::catalog::{Origin, OriginRef, TestAttrs};

        let yaml_entries = vec![CatalogEntry {
            id: "ext/api_smoke".to_string(),
            id_hash: None,
            package: "external".to_string(),
            target_kind: "external".to_string(),
            target_name: "api_smoke".to_string(),
            path: "api_smoke".to_string(),
            summary: Some("API smoke test".to_string()),
            details_markdown: None,
            tags: vec!["smoke".to_string()],
            owner: None,
            ticket: None,
            timeout: None,
            attrs: TestAttrs::default(),
            source: None,
            origin: Origin::ExternalYaml,
            origin_ref: Some(OriginRef::Yaml {
                yaml_file: PathBuf::from("tests/catalog/api.yml"),
            }),
        }];

        let result = merge_catalog_entries(vec![], yaml_entries);
        assert!(result.is_ok());
        let entries = result.unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].id, "ext/api_smoke");
        assert_eq!(entries[0].origin, Origin::ExternalYaml);
    }

    /// Verifies merging rustdoc and yaml entries combines and sorts them.
    #[test]
    fn test_merge_catalog_entries_both_origins() {
        use crate::catalog::{Origin, OriginRef, TestAttrs};

        let rustdoc_entries = vec![CatalogEntry {
            id: "pkg/lib:pkg::test_rust".to_string(),
            id_hash: None,
            package: "pkg".to_string(),
            target_kind: "lib".to_string(),
            target_name: "pkg".to_string(),
            path: "test_rust".to_string(),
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
        }];

        let yaml_entries = vec![CatalogEntry {
            id: "ext/test_external".to_string(),
            id_hash: None,
            package: "external".to_string(),
            target_kind: "external".to_string(),
            target_name: "test_external".to_string(),
            path: "test_external".to_string(),
            summary: Some("External test".to_string()),
            details_markdown: None,
            tags: vec![],
            owner: None,
            ticket: None,
            timeout: None,
            attrs: TestAttrs::default(),
            source: None,
            origin: Origin::ExternalYaml,
            origin_ref: Some(OriginRef::Yaml {
                yaml_file: PathBuf::from("tests.yml"),
            }),
        }];

        let result = merge_catalog_entries(rustdoc_entries, yaml_entries);
        assert!(result.is_ok());
        let entries = result.unwrap();
        assert_eq!(entries.len(), 2);

        // Should be sorted by ID: ext/test_external comes before pkg/lib:pkg::test_rust
        assert_eq!(entries[0].id, "ext/test_external");
        assert_eq!(entries[0].origin, Origin::ExternalYaml);
        assert_eq!(entries[1].id, "pkg/lib:pkg::test_rust");
        assert_eq!(entries[1].origin, Origin::Rustdoc);
    }

    /// Verifies merging detects and reports duplicate test IDs.
    #[test]
    fn test_merge_catalog_entries_detects_duplicate_ids() {
        use crate::catalog::{Origin, TestAttrs};

        // Create two entries with the same ID (this shouldn't happen in practice
        // because YAML IDs are prefixed with ext/, but we test the detection)
        let rustdoc_entries = vec![CatalogEntry {
            id: "duplicate_id".to_string(),
            id_hash: None,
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
            origin_ref: None,
        }];

        let yaml_entries = vec![CatalogEntry {
            id: "duplicate_id".to_string(),
            id_hash: None,
            package: "external".to_string(),
            target_kind: "external".to_string(),
            target_name: "test".to_string(),
            path: "test".to_string(),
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

        let result = merge_catalog_entries(rustdoc_entries, yaml_entries);
        assert!(result.is_err());
        let err = result.unwrap_err();
        assert!(err.to_string().contains("Duplicate test IDs"));
        assert!(err.to_string().contains("duplicate_id"));
    }

    /// Verifies ext/ prefix prevents ID collision with rustdoc tests.
    #[test]
    fn test_unified_catalog_unique_ids() {
        use crate::catalog::{Origin, OriginRef, TestAttrs};

        // Verify that YAML tests with ext/ prefix don't collide with rustdoc tests
        let rustdoc_entries = vec![CatalogEntry {
            id: "my_crate/lib:my_crate::api_smoke".to_string(), // Rustdoc ID format
            id_hash: None,
            package: "my_crate".to_string(),
            target_kind: "lib".to_string(),
            target_name: "my_crate".to_string(),
            path: "api_smoke".to_string(),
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
        }];

        let yaml_entries = vec![CatalogEntry {
            id: "ext/api_smoke".to_string(), // YAML ID format with ext/ prefix
            id_hash: None,
            package: "external".to_string(),
            target_kind: "external".to_string(),
            target_name: "api_smoke".to_string(),
            path: "api_smoke".to_string(),
            summary: Some("API smoke test".to_string()),
            details_markdown: None,
            tags: vec![],
            owner: None,
            ticket: None,
            timeout: None,
            attrs: TestAttrs::default(),
            source: None,
            origin: Origin::ExternalYaml,
            origin_ref: Some(OriginRef::Yaml {
                yaml_file: PathBuf::from("tests.yml"),
            }),
        }];

        // These should NOT collide because the ID formats are different
        let result = merge_catalog_entries(rustdoc_entries, yaml_entries);
        assert!(result.is_ok());
        let entries = result.unwrap();
        assert_eq!(entries.len(), 2);

        // Verify both entries are present
        let ids: Vec<&str> = entries.iter().map(|e| e.id.as_str()).collect();
        assert!(ids.contains(&"ext/api_smoke"));
        assert!(ids.contains(&"my_crate/lib:my_crate::api_smoke"));
    }

    /// Verifies origin and origin_ref fields preserved after merge.
    #[test]
    fn test_origin_field_correct_after_merge() {
        use crate::catalog::{Origin, OriginRef, TestAttrs};

        let rustdoc_entries = vec![CatalogEntry {
            id: "pkg/lib:pkg::test_rust".to_string(),
            id_hash: None,
            package: "pkg".to_string(),
            target_kind: "lib".to_string(),
            target_name: "pkg".to_string(),
            path: "test_rust".to_string(),
            summary: None,
            details_markdown: None,
            tags: vec![],
            owner: None,
            ticket: None,
            timeout: None,
            attrs: TestAttrs::default(),
            source: None,
            origin: Origin::Rustdoc,
            origin_ref: Some(OriginRef::Rustdoc {
                file: Some(PathBuf::from("src/lib.rs")),
                line: Some(42),
            }),
        }];

        let yaml_entries = vec![CatalogEntry {
            id: "ext/test_yaml".to_string(),
            id_hash: None,
            package: "external".to_string(),
            target_kind: "external".to_string(),
            target_name: "test_yaml".to_string(),
            path: "test_yaml".to_string(),
            summary: Some("YAML test".to_string()),
            details_markdown: None,
            tags: vec![],
            owner: None,
            ticket: None,
            timeout: None,
            attrs: TestAttrs::default(),
            source: None,
            origin: Origin::ExternalYaml,
            origin_ref: Some(OriginRef::Yaml {
                yaml_file: PathBuf::from("tests/catalog/tests.yml"),
            }),
        }];

        let result = merge_catalog_entries(rustdoc_entries, yaml_entries);
        assert!(result.is_ok());
        let entries = result.unwrap();

        // Find and verify the rustdoc entry
        let rustdoc_entry = entries.iter().find(|e| e.id == "pkg/lib:pkg::test_rust").unwrap();
        assert_eq!(rustdoc_entry.origin, Origin::Rustdoc);
        match &rustdoc_entry.origin_ref {
            Some(OriginRef::Rustdoc { file, line }) => {
                assert_eq!(file, &Some(PathBuf::from("src/lib.rs")));
                assert_eq!(line, &Some(42));
            }
            _ => panic!("Expected OriginRef::Rustdoc"),
        }

        // Find and verify the YAML entry
        let yaml_entry = entries.iter().find(|e| e.id == "ext/test_yaml").unwrap();
        assert_eq!(yaml_entry.origin, Origin::ExternalYaml);
        match &yaml_entry.origin_ref {
            Some(OriginRef::Yaml { yaml_file }) => {
                assert_eq!(yaml_file, &PathBuf::from("tests/catalog/tests.yml"));
            }
            _ => panic!("Expected OriginRef::Yaml"),
        }
    }
}
