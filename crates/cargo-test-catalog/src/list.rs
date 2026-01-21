// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! List command implementation for displaying the test catalog.
//!
//! This module provides the core functionality for the `list` subcommand, which:
//!
//! 1. Discovers tests from Rust source files (default) or rustdoc JSON
//! 2. Converts discovered tests to catalog entries
//! 3. Formats the output according to the specified format (table, json, md)
//! 4. Writes to stdout
//!
//! # Discovery Methods
//!
//! The list command supports two discovery methods:
//!
//! - **source** (default): Parses Rust source files directly using `syn`.
//!   This is fast, works offline, and doesn't require nightly Rust.
//! - **rustdoc**: Uses pre-generated rustdoc JSON files from `target/doc/`.
//!   Requires running `cargo test-catalog build` first (deprecated).
//!
//! # Output Formats
//!
//! ## Table Format (default)
//!
//! The default table format displays tests in a human-readable table with columns:
//! - ID: The stable unique test identifier
//! - Tags: Comma-separated list of classification tags
//! - Summary: Short description (truncated with ellipsis if too long)
//!
//! ## JSON Format (`--format json`)
//!
//! Outputs a JSON array of catalog entries for machine parsing.
//! Each entry includes all metadata fields.
//!
//! ## Markdown Format (`--format md`)
//!
//! Outputs a markdown table suitable for documentation or rendering.
//!
//! # Example
//!
//! ```no_run
//! use std::path::PathBuf;
//! use cargo_test_catalog::list::{ListConfig, execute_list, OutputFormat};
//! use cargo_test_catalog::filter::FilterConfig;
//!
//! let config = ListConfig {
//!     workspace_path: Some(PathBuf::from("/path/to/workspace")),
//!     format: OutputFormat::Table,
//!     long: false,
//!     filter_config: FilterConfig::default(),
//!     yaml_path: None,
//! };
//!
//! let result = execute_list(&config)?;
//! println!("Listed {} entries", result.entry_count);
//! # Ok::<(), anyhow::Error>(())
//! ```

use std::io::{self, Write};
use std::path::PathBuf;

use anyhow::{Context, Result};

use crate::catalog::CatalogEntry;
use crate::export::{extract_catalog_entries, extract_yaml_catalog_entries, merge_catalog_entries};
use crate::filter::{FilterConfig, apply_filters};
use crate::parse::parse_all_workspace_json;
use crate::rust_discovery::discover_catalog_entries_from_source;

/// Test discovery method for the list command.
///
/// Determines how tests are discovered in the workspace.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DiscoveryMethod {
    /// Parse Rust source files directly using `syn`.
    ///
    /// This is the default method. It's fast, works offline, and doesn't
    /// require nightly Rust.
    #[default]
    Source,

    /// Use pre-generated rustdoc JSON files from `target/doc/`.
    ///
    /// This method requires running `cargo test-catalog build` first.
    /// It's deprecated in favor of source-based discovery.
    Rustdoc,

    /// Try source first, fall back to rustdoc if no tests found.
    Auto,
}

impl std::str::FromStr for DiscoveryMethod {
    type Err = anyhow::Error;

    fn from_str(s: &str) -> Result<Self> {
        match s.to_lowercase().as_str() {
            "source" => Ok(Self::Source),
            "rustdoc" => Ok(Self::Rustdoc),
            "auto" => Ok(Self::Auto),
            _ => anyhow::bail!(
                "Unknown discovery method '{}'. Valid options: source, rustdoc, auto",
                s
            ),
        }
    }
}

/// Default maximum width for the summary column in table format.
///
/// Summaries longer than this will be truncated with an ellipsis.
pub const DEFAULT_SUMMARY_WIDTH: usize = 50;

/// Default maximum width for the ID column in table format.
pub const DEFAULT_ID_WIDTH: usize = 50;

/// Default maximum width for the tags column in table format.
pub const DEFAULT_TAGS_WIDTH: usize = 25;

/// Output format for the list command.
///
/// Determines how the test catalog entries are formatted for display.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum OutputFormat {
    /// Human-readable fixed-width table format.
    ///
    /// Displays columns: ID | Tags | Summary
    /// Long summaries are truncated with ellipsis.
    #[default]
    Table,

    /// JSON array format for machine parsing.
    ///
    /// Each element is a complete catalog entry with all fields.
    Json,

    /// Markdown table format.
    ///
    /// Uses standard markdown table syntax with `|` delimiters.
    Markdown,
}

impl std::str::FromStr for OutputFormat {
    type Err = anyhow::Error;

    /// Parse an output format from a string.
    ///
    /// Accepts case-insensitive strings: "table", "json", "md", "markdown".
    ///
    /// # Arguments
    ///
    /// * `s` - The format string to parse.
    ///
    /// # Returns
    ///
    /// The corresponding `OutputFormat` variant, or an error for unknown formats.
    ///
    /// # Example
    ///
    /// ```
    /// use std::str::FromStr;
    /// use cargo_test_catalog::list::OutputFormat;
    ///
    /// assert_eq!(OutputFormat::from_str("table").unwrap(), OutputFormat::Table);
    /// assert_eq!(OutputFormat::from_str("JSON").unwrap(), OutputFormat::Json);
    /// assert_eq!(OutputFormat::from_str("md").unwrap(), OutputFormat::Markdown);
    /// ```
    fn from_str(s: &str) -> Result<Self> {
        match s.to_lowercase().as_str() {
            "table" => Ok(Self::Table),
            "json" => Ok(Self::Json),
            "md" | "markdown" => Ok(Self::Markdown),
            _ => anyhow::bail!(
                "Unsupported output format: '{}'. Supported formats: table, json, md",
                s
            ),
        }
    }
}

/// Configuration for the list command.
///
/// This struct contains all the parameters needed to execute the list
/// operation, including the workspace path, output format, and display options.
#[derive(Debug, Clone)]
pub struct ListConfig {
    /// Path to the workspace root.
    ///
    /// If `None`, the current working directory is used.
    pub workspace_path: Option<PathBuf>,

    /// Output format for displaying the catalog.
    pub format: OutputFormat,

    /// Include full details_markdown in output.
    ///
    /// When `true`, the JSON and markdown formats include the complete
    /// documentation. For table format, this adds an additional details column.
    pub long: bool,

    /// Filter configuration for filtering catalog entries.
    ///
    /// When filters are specified, only entries matching all filter criteria
    /// will be included in the output. Filters use AND semantics.
    pub filter_config: FilterConfig,

    /// Path to discover external YAML test definitions.
    ///
    /// If provided, YAML test definition files will be discovered from this
    /// directory and merged into the output. YAML tests have IDs prefixed with
    /// `ext/` to avoid collisions with source-discovered tests.
    pub yaml_path: Option<PathBuf>,

    /// Test discovery method.
    ///
    /// Determines how tests are discovered in the workspace:
    /// - `Source` (default): Parse Rust source files directly
    /// - `Rustdoc`: Use pre-generated rustdoc JSON files (deprecated)
    /// - `Auto`: Try source first, fall back to rustdoc
    pub discovery: DiscoveryMethod,
}

impl Default for ListConfig {
    fn default() -> Self {
        Self {
            workspace_path: None,
            format: OutputFormat::Table,
            long: false,
            filter_config: FilterConfig::default(),
            yaml_path: None,
            discovery: DiscoveryMethod::default(),
        }
    }
}

impl ListConfig {
    /// Create a new ListConfig with the specified parameters.
    ///
    /// # Arguments
    ///
    /// * `workspace_path` - Optional path to the workspace root.
    /// * `format` - Output format for displaying the catalog.
    /// * `long` - Whether to include full details_markdown.
    pub fn new(workspace_path: Option<PathBuf>, format: OutputFormat, long: bool) -> Self {
        Self {
            workspace_path,
            format,
            long,
            filter_config: FilterConfig::default(),
            yaml_path: None,
            discovery: DiscoveryMethod::default(),
        }
    }

    /// Create a new ListConfig with the specified parameters and filter configuration.
    ///
    /// # Arguments
    ///
    /// * `workspace_path` - Optional path to the workspace root.
    /// * `format` - Output format for displaying the catalog.
    /// * `long` - Whether to include full details_markdown.
    /// * `filter_config` - Filter configuration for filtering catalog entries.
    pub fn new_with_filters(
        workspace_path: Option<PathBuf>,
        format: OutputFormat,
        long: bool,
        filter_config: FilterConfig,
    ) -> Self {
        Self {
            workspace_path,
            format,
            long,
            filter_config,
            yaml_path: None,
            discovery: DiscoveryMethod::default(),
        }
    }

    /// Create a new ListConfig with YAML path for external test definitions.
    ///
    /// # Arguments
    ///
    /// * `workspace_path` - Optional path to the workspace root.
    /// * `format` - Output format for displaying the catalog.
    /// * `long` - Whether to include full details_markdown.
    /// * `filter_config` - Filter configuration for filtering catalog entries.
    /// * `yaml_path` - Optional path to discover external YAML test definitions.
    pub fn new_with_yaml(
        workspace_path: Option<PathBuf>,
        format: OutputFormat,
        long: bool,
        filter_config: FilterConfig,
        yaml_path: Option<PathBuf>,
    ) -> Self {
        Self {
            workspace_path,
            format,
            long,
            filter_config,
            yaml_path,
            discovery: DiscoveryMethod::default(),
        }
    }

    /// Create a new ListConfig with all options including discovery method.
    ///
    /// # Arguments
    ///
    /// * `workspace_path` - Optional path to the workspace root.
    /// * `format` - Output format for displaying the catalog.
    /// * `long` - Whether to include full details_markdown.
    /// * `filter_config` - Filter configuration for filtering catalog entries.
    /// * `yaml_path` - Optional path to discover external YAML test definitions.
    /// * `discovery` - Test discovery method (source, rustdoc, auto).
    pub fn new_with_discovery(
        workspace_path: Option<PathBuf>,
        format: OutputFormat,
        long: bool,
        filter_config: FilterConfig,
        yaml_path: Option<PathBuf>,
        discovery: DiscoveryMethod,
    ) -> Self {
        Self {
            workspace_path,
            format,
            long,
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

/// Result of the list operation.
///
/// This struct contains information about the completed list operation,
/// including the number of entries displayed.
#[derive(Debug, Clone)]
pub struct ListResult {
    /// Number of catalog entries listed.
    ///
    /// This is the total number of test functions discovered across all
    /// crates in the workspace.
    pub entry_count: usize,

    /// Number of crates processed.
    ///
    /// This is the number of rustdoc JSON files that were successfully parsed.
    pub crates_processed: usize,
}

/// Execute the list command to display the test catalog.
///
/// This is the main entry point for the list functionality. It:
///
/// 1. Resolves the workspace path
/// 2. Discovers tests using the configured method (source or rustdoc)
/// 3. Converts tests to catalog entries
/// 4. Formats the output according to the specified format
/// 5. Writes to stdout
///
/// # Arguments
///
/// * `config` - Configuration for the list operation.
///
/// # Returns
///
/// A `ListResult` containing information about the completed operation.
///
/// # Errors
///
/// Returns an error if:
/// - The workspace path cannot be resolved
/// - Test discovery fails
/// - Writing to stdout fails
///
/// # Example
///
/// ```no_run
/// use cargo_test_catalog::list::{ListConfig, execute_list};
///
/// let config = ListConfig::default();
/// let result = execute_list(&config)?;
/// println!("Listed {} test entries from {} crates",
///     result.entry_count, result.crates_processed);
/// # Ok::<(), anyhow::Error>(())
/// ```
pub fn execute_list(config: &ListConfig) -> Result<ListResult> {
    // Step 1: Resolve the workspace path
    let workspace_path = config.effective_workspace_path()?;

    // Step 2: Discover tests based on the configured method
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

    // Step 3: Discover and extract YAML tests if yaml_path is configured
    let yaml_entries = if let Some(yaml_path) = &config.yaml_path {
        extract_yaml_catalog_entries(yaml_path)?
    } else {
        Vec::new()
    };

    // Step 4: Merge entries and validate ID uniqueness
    let all_entries = merge_catalog_entries(discovered_entries, yaml_entries)?;

    // Step 5: Apply filters to entries
    let entries = apply_filters(&all_entries, &config.filter_config);
    let entry_count = entries.len();

    // Step 6: Format and write output
    let output = format_output(&entries, config)?;
    write_output(&output)?;

    Ok(ListResult {
        entry_count,
        crates_processed,
    })
}

/// Format catalog entries according to the specified output format.
///
/// # Arguments
///
/// * `entries` - The catalog entries to format.
/// * `config` - Configuration specifying the output format and options.
///
/// # Returns
///
/// The formatted output as a string.
pub fn format_output(entries: &[CatalogEntry], config: &ListConfig) -> Result<String> {
    match config.format {
        OutputFormat::Table => format_table(entries, config.long),
        OutputFormat::Json => format_json(entries, config.long),
        OutputFormat::Markdown => format_markdown(entries, config.long),
    }
}

/// Format entries as a human-readable table.
///
/// The table has fixed-width columns:
/// - ID: Test identifier (truncated if too long)
/// - Tags: Comma-separated tags (truncated if too long)
/// - Summary: First line of documentation (truncated with ellipsis)
///
/// In long mode, an additional "Details" column is added.
///
/// # Arguments
///
/// * `entries` - The catalog entries to format.
/// * `long` - Whether to include the details column.
///
/// # Returns
///
/// The formatted table as a string.
fn format_table(entries: &[CatalogEntry], long: bool) -> Result<String> {
    let mut output = String::new();

    // Calculate column widths based on content, with max limits
    // Use clamp to ensure minimum width for headers ("ID", "Tags")
    let id_width = entries.iter().map(|e| e.id.len()).max().unwrap_or(2).clamp(2, DEFAULT_ID_WIDTH);

    let tags_width = entries
        .iter()
        .map(|e| e.tags.join(", ").len())
        .max()
        .unwrap_or(4)
        .clamp(4, DEFAULT_TAGS_WIDTH);

    let summary_width = DEFAULT_SUMMARY_WIDTH;

    // Print header
    if long {
        output.push_str(&format!(
            "{:<id_width$}  {:<tags_width$}  {:<summary_width$}  Details\n",
            "ID",
            "Tags",
            "Summary",
            id_width = id_width,
            tags_width = tags_width,
            summary_width = summary_width,
        ));

        // Header separator
        output.push_str(&format!(
            "{:-<id_width$}  {:-<tags_width$}  {:-<summary_width$}  {:-<40}\n",
            "",
            "",
            "",
            "",
            id_width = id_width,
            tags_width = tags_width,
            summary_width = summary_width,
        ));
    } else {
        output.push_str(&format!(
            "{:<id_width$}  {:<tags_width$}  Summary\n",
            "ID",
            "Tags",
            id_width = id_width,
            tags_width = tags_width,
        ));

        // Header separator
        output.push_str(&format!(
            "{:-<id_width$}  {:-<tags_width$}  {:-<summary_width$}\n",
            "",
            "",
            "",
            id_width = id_width,
            tags_width = tags_width,
            summary_width = summary_width,
        ));
    }

    // Print each entry
    for entry in entries {
        let id = truncate_with_ellipsis(&entry.id, id_width);
        let tags = truncate_with_ellipsis(&entry.tags.join(", "), tags_width);
        let summary = truncate_with_ellipsis(entry.summary.as_deref().unwrap_or(""), summary_width);

        if long {
            // In long mode, include truncated details on the same line
            let details = entry
                .details_markdown
                .as_deref()
                .map(|d| {
                    // Replace newlines with spaces for single-line display
                    d.replace('\n', " ")
                })
                .unwrap_or_default();
            let details_truncated = truncate_with_ellipsis(&details, 40);

            output.push_str(&format!(
                "{:<id_width$}  {:<tags_width$}  {:<summary_width$}  {}\n",
                id,
                tags,
                summary,
                details_truncated,
                id_width = id_width,
                tags_width = tags_width,
                summary_width = summary_width,
            ));
        } else {
            output.push_str(&format!(
                "{:<id_width$}  {:<tags_width$}  {}\n",
                id,
                tags,
                summary,
                id_width = id_width,
                tags_width = tags_width,
            ));
        }
    }

    // Print footer with count
    if !entries.is_empty() {
        output.push_str(&format!("\nTotal: {} test(s)\n", entries.len()));
    } else {
        output.push_str("No tests found.\n");
    }

    Ok(output)
}

/// Truncate a string to the specified width, adding ellipsis if truncated.
///
/// If the string is longer than `max_width`, it is truncated and "..." is
/// appended. The ellipsis counts toward the total width, so the actual text
/// portion will be `max_width - 3` characters.
///
/// # Arguments
///
/// * `s` - The string to truncate.
/// * `max_width` - The maximum width including ellipsis.
///
/// # Returns
///
/// The truncated string, or the original if it fits.
///
/// # Example
///
/// ```
/// use cargo_test_catalog::list::truncate_with_ellipsis;
///
/// assert_eq!(truncate_with_ellipsis("hello", 10), "hello");
/// assert_eq!(truncate_with_ellipsis("hello world", 8), "hello...");
/// ```
pub fn truncate_with_ellipsis(s: &str, max_width: usize) -> String {
    if max_width <= 3 {
        // Edge case: if max_width is too small, just return truncated string
        return s.chars().take(max_width).collect();
    }

    if s.chars().count() <= max_width {
        s.to_string()
    } else {
        let truncated: String = s.chars().take(max_width - 3).collect();
        format!("{}...", truncated)
    }
}

/// Format entries as a JSON array.
///
/// In long mode, the full `details_markdown` field is included.
/// In normal mode, the `details_markdown` field is omitted to reduce output size.
///
/// # Arguments
///
/// * `entries` - The catalog entries to format.
/// * `long` - Whether to include details_markdown.
///
/// # Returns
///
/// The JSON array as a pretty-printed string.
fn format_json(entries: &[CatalogEntry], long: bool) -> Result<String> {
    if long {
        // Include all fields including details_markdown
        serde_json::to_string_pretty(entries).context("Failed to serialize entries to JSON")
    } else {
        // Create a simplified view without details_markdown
        let simplified: Vec<serde_json::Value> = entries
            .iter()
            .map(|e| {
                let mut obj = serde_json::json!({
                    "id": e.id,
                    "package": e.package,
                    "target_kind": e.target_kind,
                    "target_name": e.target_name,
                    "path": e.path,
                    "attrs": e.attrs,
                    "origin": e.origin,
                });

                // Only include non-empty optional fields
                if let Some(ref summary) = e.summary {
                    obj["summary"] = serde_json::Value::String(summary.clone());
                }
                if !e.tags.is_empty() {
                    obj["tags"] = serde_json::Value::Array(
                        e.tags.iter().map(|t| serde_json::Value::String(t.clone())).collect(),
                    );
                }
                if let Some(ref owner) = e.owner {
                    obj["owner"] = serde_json::Value::String(owner.clone());
                }
                if let Some(ref ticket) = e.ticket {
                    obj["ticket"] = serde_json::Value::String(ticket.clone());
                }
                if let Some(ref timeout) = e.timeout {
                    obj["timeout"] = serde_json::Value::String(timeout.clone());
                }
                if let Some(ref source) = e.source {
                    obj["source"] = serde_json::json!({
                        "file": source.file,
                        "line": source.line,
                    });
                }

                obj
            })
            .collect();

        serde_json::to_string_pretty(&simplified).context("Failed to serialize entries to JSON")
    }
}

/// Format entries as a markdown table.
///
/// The table uses standard markdown syntax:
/// ```markdown
/// | ID | Tags | Summary |
/// |----|------|---------|
/// | test_id | tag1, tag2 | Test summary |
/// ```
///
/// In long mode, a "Details" column is added.
///
/// # Arguments
///
/// * `entries` - The catalog entries to format.
/// * `long` - Whether to include the details column.
///
/// # Returns
///
/// The markdown table as a string.
fn format_markdown(entries: &[CatalogEntry], long: bool) -> Result<String> {
    let mut output = String::new();

    // Print header
    if long {
        output.push_str("| ID | Tags | Summary | Details |\n");
        output.push_str("|---|---|---|---|\n");
    } else {
        output.push_str("| ID | Tags | Summary |\n");
        output.push_str("|---|---|---|\n");
    }

    // Print each entry
    for entry in entries {
        let id = escape_markdown_cell(&entry.id);
        let tags = escape_markdown_cell(&entry.tags.join(", "));
        let summary = escape_markdown_cell(entry.summary.as_deref().unwrap_or(""));

        if long {
            let details = entry
                .details_markdown
                .as_deref()
                .map(|d| {
                    // Replace newlines with <br> for markdown rendering
                    d.replace('\n', "<br>")
                })
                .unwrap_or_default();
            let details_escaped = escape_markdown_cell(&details);

            output.push_str(&format!(
                "| {} | {} | {} | {} |\n",
                id, tags, summary, details_escaped
            ));
        } else {
            output.push_str(&format!("| {} | {} | {} |\n", id, tags, summary));
        }
    }

    // Print footer with count
    output.push_str(&format!("\n*Total: {} test(s)*\n", entries.len()));

    Ok(output)
}

/// Escape special characters for use in a markdown table cell.
///
/// Pipe characters (`|`) must be escaped to avoid breaking the table structure.
/// Also handles other special characters that could cause rendering issues.
///
/// # Arguments
///
/// * `s` - The string to escape.
///
/// # Returns
///
/// The escaped string safe for use in a markdown table cell.
fn escape_markdown_cell(s: &str) -> String {
    s.replace('|', "\\|").replace('\n', " ")
}

/// Write the formatted output to stdout.
///
/// # Arguments
///
/// * `output` - The formatted output to write.
///
/// # Errors
///
/// Returns an error if writing to stdout fails.
fn write_output(output: &str) -> Result<()> {
    let stdout = io::stdout();
    let mut handle = stdout.lock();

    handle.write_all(output.as_bytes()).context("Failed to write to stdout")?;

    // Ensure trailing newline if not already present
    if !output.ends_with('\n') {
        handle.write_all(b"\n").context("Failed to write newline to stdout")?;
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::{Origin, TestAttrs};

    // =========================================================================
    // OutputFormat Tests
    // =========================================================================

    /// Verifies table format parses case-insensitively.
    #[test]
    fn test_output_format_from_str_table() {
        assert_eq!(
            "table".parse::<OutputFormat>().unwrap(),
            OutputFormat::Table
        );
        assert_eq!(
            "TABLE".parse::<OutputFormat>().unwrap(),
            OutputFormat::Table
        );
        assert_eq!(
            "Table".parse::<OutputFormat>().unwrap(),
            OutputFormat::Table
        );
    }

    /// Verifies json format parses case-insensitively.
    #[test]
    fn test_output_format_from_str_json() {
        assert_eq!("json".parse::<OutputFormat>().unwrap(), OutputFormat::Json);
        assert_eq!("JSON".parse::<OutputFormat>().unwrap(), OutputFormat::Json);
    }

    /// Verifies markdown format parses from md or markdown.
    #[test]
    fn test_output_format_from_str_markdown() {
        assert_eq!(
            "md".parse::<OutputFormat>().unwrap(),
            OutputFormat::Markdown
        );
        assert_eq!(
            "MD".parse::<OutputFormat>().unwrap(),
            OutputFormat::Markdown
        );
        assert_eq!(
            "markdown".parse::<OutputFormat>().unwrap(),
            OutputFormat::Markdown
        );
        assert_eq!(
            "Markdown".parse::<OutputFormat>().unwrap(),
            OutputFormat::Markdown
        );
    }

    /// Verifies invalid format returns error.
    #[test]
    fn test_output_format_from_str_invalid() {
        let result = "xml".parse::<OutputFormat>();
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("Unsupported output format"));
    }

    // =========================================================================
    // ListConfig Tests
    // =========================================================================

    /// Verifies ListConfig default has table format and no long.
    #[test]
    fn test_list_config_default() {
        let config = ListConfig::default();
        assert!(config.workspace_path.is_none());
        assert_eq!(config.format, OutputFormat::Table);
        assert!(!config.long);
    }

    /// Verifies ListConfig::new sets all fields correctly.
    #[test]
    fn test_list_config_new() {
        let config = ListConfig::new(Some(PathBuf::from("/tmp/test")), OutputFormat::Json, true);
        assert_eq!(config.workspace_path, Some(PathBuf::from("/tmp/test")));
        assert_eq!(config.format, OutputFormat::Json);
        assert!(config.long);
    }

    // =========================================================================
    // Truncation Tests
    // =========================================================================

    /// Verifies short strings are not truncated.
    #[test]
    fn test_truncate_short_string() {
        assert_eq!(truncate_with_ellipsis("hello", 10), "hello");
        assert_eq!(truncate_with_ellipsis("hi", 5), "hi");
    }

    /// Verifies strings at exact width are not truncated.
    #[test]
    fn test_truncate_exact_length() {
        assert_eq!(truncate_with_ellipsis("hello", 5), "hello");
    }

    /// Verifies long strings are truncated with ellipsis.
    #[test]
    fn test_truncate_long_string() {
        assert_eq!(truncate_with_ellipsis("hello world", 8), "hello...");
        assert_eq!(
            truncate_with_ellipsis("this is a long string", 10),
            "this is..."
        );
    }

    /// Verifies very small width truncates without ellipsis.
    #[test]
    fn test_truncate_very_small_width() {
        // Edge case: width too small for ellipsis
        assert_eq!(truncate_with_ellipsis("hello", 3), "hel");
        assert_eq!(truncate_with_ellipsis("hello", 2), "he");
    }

    /// Verifies empty string remains empty.
    #[test]
    fn test_truncate_empty_string() {
        assert_eq!(truncate_with_ellipsis("", 10), "");
    }

    // =========================================================================
    // Table Format Tests
    // =========================================================================

    /// Verifies table format shows message for empty entries.
    #[test]
    fn test_format_table_empty() {
        let entries: Vec<CatalogEntry> = vec![];
        let result = format_table(&entries, false).unwrap();
        assert!(result.contains("No tests found"));
    }

    /// Verifies table format shows entry data and count.
    #[test]
    fn test_format_table_single_entry() {
        let entry = create_test_entry("test_foo", vec!["smoke"], Some("Test summary"));
        let entries = vec![entry];

        let result = format_table(&entries, false).unwrap();

        assert!(result.contains("ID"));
        assert!(result.contains("Tags"));
        assert!(result.contains("Summary"));
        assert!(result.contains("test_foo"));
        assert!(result.contains("smoke"));
        assert!(result.contains("Test summary"));
        assert!(result.contains("Total: 1 test(s)"));
    }

    /// Verifies table long mode includes details column.
    #[test]
    fn test_format_table_long_mode() {
        let entry = CatalogEntry {
            id_hash: None,
            id: "pkg/lib:pkg::test".to_string(),
            package: "pkg".to_string(),
            target_kind: "lib".to_string(),
            target_name: "pkg".to_string(),
            path: "test".to_string(),
            summary: Some("Summary".to_string()),
            details_markdown: Some("Full details\nwith newlines".to_string()),
            tags: vec![],
            owner: None,
            ticket: None,
            timeout: None,
            attrs: TestAttrs::default(),
            source: None,
            origin: Origin::Rustdoc,
            origin_ref: None,
        };
        let entries = vec![entry];

        let result = format_table(&entries, true).unwrap();

        assert!(result.contains("Details"));
        // Newlines should be replaced with spaces in table mode
        assert!(result.contains("Full details with newlines"));
    }

    // =========================================================================
    // JSON Format Tests
    // =========================================================================

    /// Verifies JSON format returns empty array for no entries.
    #[test]
    fn test_format_json_empty() {
        let entries: Vec<CatalogEntry> = vec![];
        let result = format_json(&entries, false).unwrap();
        assert_eq!(result.trim(), "[]");
    }

    /// Verifies JSON format produces valid JSON array.
    #[test]
    fn test_format_json_valid_array() {
        let entry = create_test_entry("test_foo", vec!["smoke"], Some("Summary"));
        let entries = vec![entry];

        let result = format_json(&entries, false).unwrap();

        // Verify it's valid JSON
        let parsed: serde_json::Value = serde_json::from_str(&result).unwrap();
        assert!(parsed.is_array());
        assert_eq!(parsed.as_array().unwrap().len(), 1);
    }

    /// Verifies JSON long mode includes details_markdown.
    #[test]
    fn test_format_json_long_includes_details() {
        let entry = CatalogEntry {
            id_hash: None,
            id: "pkg/lib:pkg::test".to_string(),
            package: "pkg".to_string(),
            target_kind: "lib".to_string(),
            target_name: "pkg".to_string(),
            path: "test".to_string(),
            summary: Some("Summary".to_string()),
            details_markdown: Some("Full details".to_string()),
            tags: vec![],
            owner: None,
            ticket: None,
            timeout: None,
            attrs: TestAttrs::default(),
            source: None,
            origin: Origin::Rustdoc,
            origin_ref: None,
        };
        let entries = vec![entry];

        let result_short = format_json(&entries, false).unwrap();
        let result_long = format_json(&entries, true).unwrap();

        // Short mode should not include details_markdown
        assert!(!result_short.contains("Full details"));

        // Long mode should include details_markdown
        assert!(result_long.contains("Full details"));
    }

    // =========================================================================
    // Markdown Format Tests
    // =========================================================================

    /// Verifies markdown format has headers for empty entries.
    #[test]
    fn test_format_markdown_empty() {
        let entries: Vec<CatalogEntry> = vec![];
        let result = format_markdown(&entries, false).unwrap();

        // Should still have headers
        assert!(result.contains("| ID | Tags | Summary |"));
        assert!(result.contains("|---|---|---|"));
        assert!(result.contains("*Total: 0 test(s)*"));
    }

    /// Verifies markdown format produces valid table structure.
    #[test]
    fn test_format_markdown_valid_table() {
        let entry = create_test_entry("test_foo", vec!["smoke"], Some("Summary"));
        let entries = vec![entry];

        let result = format_markdown(&entries, false).unwrap();

        // Verify markdown table structure
        assert!(result.contains("| ID | Tags | Summary |"));
        assert!(result.contains("|---|---|---|"));
        assert!(result.contains("| "));
        assert!(result.contains("test_foo"));
        assert!(result.contains("smoke"));
        assert!(result.contains("Summary"));
    }

    /// Verifies markdown format escapes pipe characters.
    #[test]
    fn test_format_markdown_escapes_pipe() {
        let entry = CatalogEntry {
            id_hash: None,
            id: "pkg/lib:pkg::test".to_string(),
            package: "pkg".to_string(),
            target_kind: "lib".to_string(),
            target_name: "pkg".to_string(),
            path: "test".to_string(),
            summary: Some("Summary with | pipe".to_string()),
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
        let entries = vec![entry];

        let result = format_markdown(&entries, false).unwrap();

        // Pipe should be escaped
        assert!(result.contains("\\|"));
    }

    /// Verifies markdown long mode includes details with br tags.
    #[test]
    fn test_format_markdown_long_mode() {
        let entry = CatalogEntry {
            id_hash: None,
            id: "pkg/lib:pkg::test".to_string(),
            package: "pkg".to_string(),
            target_kind: "lib".to_string(),
            target_name: "pkg".to_string(),
            path: "test".to_string(),
            summary: Some("Summary".to_string()),
            details_markdown: Some("Details\nwith newlines".to_string()),
            tags: vec![],
            owner: None,
            ticket: None,
            timeout: None,
            attrs: TestAttrs::default(),
            source: None,
            origin: Origin::Rustdoc,
            origin_ref: None,
        };
        let entries = vec![entry];

        let result = format_markdown(&entries, true).unwrap();

        assert!(result.contains("| ID | Tags | Summary | Details |"));
        assert!(result.contains("|---|---|---|---|"));
        // Newlines should become <br> in markdown
        assert!(result.contains("<br>"));
    }

    // =========================================================================
    // Helper Functions for Tests
    // =========================================================================

    fn create_test_entry(path: &str, tags: Vec<&str>, summary: Option<&str>) -> CatalogEntry {
        CatalogEntry {
            id: format!("pkg/lib:pkg::{}", path),
            id_hash: None,
            package: "pkg".to_string(),
            target_kind: "lib".to_string(),
            target_name: "pkg".to_string(),
            path: path.to_string(),
            summary: summary.map(|s| s.to_string()),
            details_markdown: None,
            tags: tags.into_iter().map(|t| t.to_string()).collect(),
            owner: None,
            ticket: None,
            timeout: None,
            attrs: TestAttrs::default(),
            source: None,
            origin: Origin::Rustdoc,
            origin_ref: None,
        }
    }
}
