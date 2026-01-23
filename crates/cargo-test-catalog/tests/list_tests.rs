// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration tests for the `list` subcommand.
//!
//! These tests verify that the list command correctly:
//! - Produces valid table output with expected columns
//! - Produces valid JSON array output for machine parsing
//! - Produces valid markdown table output
//! - Includes details_markdown in --long mode
//! - Truncates long summaries with ellipsis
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

use cargo_test_catalog::filter::FilterConfig;
use cargo_test_catalog::list::{ListConfig, OutputFormat, execute_list, format_output, truncate_with_ellipsis};
use cargo_test_catalog::rust_discovery::discover_catalog_entries_from_source;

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

/// Create a source fixture with multiple test functions for list testing.
///
/// This fixture contains:
/// - Three test functions with various attributes and documentation
/// - Tag, owner, and details metadata encoded in doc comments
fn create_source_with_tests() -> String {
    r#"/// Short summary.
/// @tag smoke
/// @tag unit
#[test]
fn test_with_short_summary() {}

/// This is a very long summary that should be truncated when displayed in table format because it
/// exceeds the maximum width allowed for the summary column.
/// @tag integration
///
/// This is additional detail that should only appear in long mode.
#[test]
fn test_with_long_summary() {}

/// Test with | pipe and other special chars.
/// @owner team|special
#[test]
fn test_with_special_chars() {}
"#
    .to_string()
}

/// Set up a Cargo workspace with one or more crates.
///
/// Each crate gets a minimal `Cargo.toml` plus a `src/lib.rs` containing the
/// provided source code.
fn setup_workspace_with_crates(tmp: &TempDir, crates: &[(&str, &str)]) -> Result<PathBuf> {
    let workspace = tmp.path().to_path_buf();
    let crates_root = workspace.join("crates");
    fs::create_dir_all(&crates_root)?;

    let members = crates
        .iter()
        .map(|(name, _)| format!("\"crates/{name}\""))
        .collect::<Vec<_>>()
        .join(", ");
    let workspace_toml = format!("[workspace]\nmembers = [{members}]\n");
    fs::write(workspace.join("Cargo.toml"), workspace_toml)?;

    for (name, source) in crates {
        let crate_dir = crates_root.join(name);
        let src_dir = crate_dir.join("src");
        fs::create_dir_all(&src_dir)?;
        let manifest = format!(
            "[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[lib]\npath = \"src/lib.rs\"\n"
        );
        fs::write(crate_dir.join("Cargo.toml"), manifest)?;
        fs::write(src_dir.join("lib.rs"), source)?;
    }

    Ok(workspace)
}

// =============================================================================
// Test: Table Format Has Expected Columns
// =============================================================================

/// Test that the table format output has the expected columns: ID, Tags, Summary.
///
/// Verifies:
/// - Header row contains ID, Tags, Summary
/// - Separator row is present
/// - Each entry row contains expected data
/// - Total count is displayed at the bottom
#[test]
fn test_table_format_has_expected_columns() -> Result<()> {
    let tmp = TempDir::new()?;
    let log = unique_log(&tmp, "table-format-columns");

    append_to_log(&log, "Setting up workspace with test fixtures...")?;

    let source = create_source_with_tests();
    let workspace = setup_workspace_with_crates(&tmp, &[("test_crate", &source)])?;

    append_to_log(&log, &format!("Workspace: {}", workspace.display()))?;

    let config = ListConfig::new_with_yaml(
        Some(workspace.clone()),
        OutputFormat::Table,
        false,
        FilterConfig::default(),
        None,
    );

    // We need to call execute_list but capture stdout
    // For simplicity, we'll use format_output directly with extracted entries
    let entries = discover_catalog_entries_from_source(&workspace)?;

    append_to_log(&log, &format!("Extracted {} entries", entries.len()))?;

    let output = format_output(&entries, &config)?;

    append_to_log(&log, &format!("Table output:\n{}", output))?;

    // Verify header row
    if !output.contains("ID") {
        append_to_log(&log, "Missing 'ID' column header")?;
        panic_with_log("Table should have ID column", &log);
    }

    if !output.contains("Tags") {
        append_to_log(&log, "Missing 'Tags' column header")?;
        panic_with_log("Table should have Tags column", &log);
    }

    if !output.contains("Summary") {
        append_to_log(&log, "Missing 'Summary' column header")?;
        panic_with_log("Table should have Summary column", &log);
    }

    // Verify separator (dashes)
    if !output.contains("---") {
        append_to_log(&log, "Missing separator row")?;
        panic_with_log("Table should have separator row", &log);
    }

    // Verify total count footer
    if !output.contains("Total:") {
        append_to_log(&log, "Missing total count footer")?;
        panic_with_log("Table should have total count footer", &log);
    }

    // Verify we have 3 tests
    if !output.contains("3 test(s)") {
        append_to_log(&log, "Expected 3 tests in footer")?;
        panic_with_log("Table should show 3 test(s)", &log);
    }

    append_to_log(&log, "Table format columns test: PASSED")?;

    Ok(())
}

// =============================================================================
// Test: JSON Format Produces Valid JSON Array
// =============================================================================

/// Test that JSON format produces a valid JSON array of catalog entries.
///
/// Verifies:
/// - Output is valid JSON
/// - Output is an array
/// - Each element has expected fields (id, package, path, etc.)
#[test]
fn test_json_format_produces_valid_array() -> Result<()> {
    let tmp = TempDir::new()?;
    let log = unique_log(&tmp, "json-format-array");

    append_to_log(&log, "Setting up workspace with test fixtures...")?;

    let source = create_source_with_tests();
    let workspace = setup_workspace_with_crates(&tmp, &[("test_crate", &source)])?;

    let config = ListConfig::new(Some(workspace.clone()), OutputFormat::Json, false);

    let entries = discover_catalog_entries_from_source(&workspace)?;

    let output = format_output(&entries, &config)?;

    append_to_log(&log, &format!("JSON output:\n{}", output))?;

    // Verify it's valid JSON
    let parsed: serde_json::Value = match serde_json::from_str(&output) {
        Ok(v) => v,
        Err(e) => {
            append_to_log(&log, &format!("JSON parse error: {e}"))?;
            panic_with_log("Output should be valid JSON", &log);
        }
    };

    // Verify it's an array
    if !parsed.is_array() {
        append_to_log(&log, "JSON output is not an array")?;
        panic_with_log("JSON output should be an array", &log);
    }

    let arr = parsed.as_array().unwrap();

    // Verify we have 3 entries
    if arr.len() != 3 {
        append_to_log(&log, &format!("Expected 3 entries, got {}", arr.len()))?;
        panic_with_log("JSON array should have 3 entries", &log);
    }

    // Verify each entry has required fields
    for (i, entry) in arr.iter().enumerate() {
        if entry.get("id").is_none() {
            append_to_log(&log, &format!("Entry {} missing 'id' field", i))?;
            panic_with_log("Each entry should have 'id' field", &log);
        }

        if entry.get("package").is_none() {
            append_to_log(&log, &format!("Entry {} missing 'package' field", i))?;
            panic_with_log("Each entry should have 'package' field", &log);
        }

        if entry.get("path").is_none() {
            append_to_log(&log, &format!("Entry {} missing 'path' field", i))?;
            panic_with_log("Each entry should have 'path' field", &log);
        }
    }

    append_to_log(&log, "JSON format array test: PASSED")?;

    Ok(())
}

// =============================================================================
// Test: Markdown Format Produces Valid Table
// =============================================================================

/// Test that markdown format produces a valid markdown table.
///
/// Verifies:
/// - Header row has pipe delimiters
/// - Separator row with dashes is present
/// - Data rows have correct structure
/// - Total count is displayed at the bottom
#[test]
fn test_markdown_format_produces_valid_table() -> Result<()> {
    let tmp = TempDir::new()?;
    let log = unique_log(&tmp, "markdown-format-table");

    append_to_log(&log, "Setting up workspace with test fixtures...")?;

    let source = create_source_with_tests();
    let workspace = setup_workspace_with_crates(&tmp, &[("test_crate", &source)])?;

    let config = ListConfig::new(Some(workspace.clone()), OutputFormat::Markdown, false);

    let entries = discover_catalog_entries_from_source(&workspace)?;

    let output = format_output(&entries, &config)?;

    append_to_log(&log, &format!("Markdown output:\n{}", output))?;

    // Verify markdown table header
    if !output.contains("| ID | Tags | Summary |") {
        append_to_log(&log, "Missing markdown header row")?;
        panic_with_log("Markdown should have header row with pipe delimiters", &log);
    }

    // Verify separator row
    if !output.contains("|---|---|---|") {
        append_to_log(&log, "Missing markdown separator row")?;
        panic_with_log("Markdown should have separator row", &log);
    }

    // Verify total count
    if !output.contains("*Total:") {
        append_to_log(&log, "Missing total count")?;
        panic_with_log("Markdown should have total count in italics", &log);
    }

    // Verify pipe character escaping (test_with_special_chars has a pipe in summary)
    if !output.contains("\\|") {
        append_to_log(&log, "Pipe character should be escaped in markdown")?;
        panic_with_log("Markdown should escape pipe characters", &log);
    }

    append_to_log(&log, "Markdown format table test: PASSED")?;

    Ok(())
}

// =============================================================================
// Test: Long Mode Includes Details
// =============================================================================

/// Test that --long mode includes details_markdown in all formats.
///
/// Verifies:
/// - Table format includes Details column in long mode
/// - JSON format includes details_markdown field in long mode
/// - Markdown format includes Details column in long mode
#[test]
fn test_long_mode_includes_details() -> Result<()> {
    let tmp = TempDir::new()?;
    let log = unique_log(&tmp, "long-mode-details");

    append_to_log(&log, "Setting up workspace with test fixtures...")?;

    let source = create_source_with_tests();
    let workspace = setup_workspace_with_crates(&tmp, &[("test_crate", &source)])?;

    // Set up configurations for short and long modes
    let config_short = ListConfig::new(Some(workspace.clone()), OutputFormat::Json, false);
    let config_long = ListConfig::new(Some(workspace.clone()), OutputFormat::Json, true);

    let entries = discover_catalog_entries_from_source(&workspace)?;

    // Test JSON format
    let output_short = format_output(&entries, &config_short)?;
    let output_long = format_output(&entries, &config_long)?;

    append_to_log(
        &log,
        &format!("Short JSON output length: {}", output_short.len()),
    )?;
    append_to_log(
        &log,
        &format!("Long JSON output length: {}", output_long.len()),
    )?;

    // Short mode should not include details_markdown
    // Note: The test fixture has "additional detail" text that should only appear in long mode
    let has_details_short = output_short.contains("additional detail");
    let has_details_long = output_long.contains("additional detail");

    if has_details_short {
        append_to_log(&log, "Short mode should not include details_markdown")?;
        panic_with_log("Short mode should not include details", &log);
    }

    if !has_details_long {
        append_to_log(&log, "Long mode should include details_markdown")?;
        panic_with_log("Long mode should include details", &log);
    }

    // Test table format
    let config_table_long = ListConfig::new(Some(workspace.clone()), OutputFormat::Table, true);
    let output_table_long = format_output(&entries, &config_table_long)?;

    append_to_log(&log, &format!("Long table output:\n{}", output_table_long))?;

    if !output_table_long.contains("Details") {
        append_to_log(&log, "Table long mode should have Details column")?;
        panic_with_log("Table long mode should have Details column", &log);
    }

    // Test markdown format
    let config_md_long = ListConfig::new(Some(workspace.clone()), OutputFormat::Markdown, true);
    let output_md_long = format_output(&entries, &config_md_long)?;

    append_to_log(&log, &format!("Long markdown output:\n{}", output_md_long))?;

    if !output_md_long.contains("| Details |") {
        append_to_log(&log, "Markdown long mode should have Details column")?;
        panic_with_log("Markdown long mode should have Details column", &log);
    }

    append_to_log(&log, "Long mode details test: PASSED")?;

    Ok(())
}

// =============================================================================
// Test: Summary Truncation with Ellipsis
// =============================================================================

/// Test that long summaries are truncated with ellipsis in table format.
///
/// Verifies:
/// - Short summaries are not truncated
/// - Long summaries are truncated with "..." at the end
/// - Truncation respects the maximum width
#[test]
fn test_summary_truncation_with_ellipsis() -> Result<()> {
    let tmp = TempDir::new()?;
    let log = unique_log(&tmp, "summary-truncation");

    append_to_log(&log, "Testing truncation function...")?;

    // Test short string (no truncation)
    let short = truncate_with_ellipsis("hello", 10);
    if short != "hello" {
        append_to_log(
            &log,
            &format!("Short string should not be truncated: got '{}'", short),
        )?;
        panic_with_log("Short string should not be truncated", &log);
    }

    // Test exact length (no truncation)
    let exact = truncate_with_ellipsis("hello", 5);
    if exact != "hello" {
        append_to_log(
            &log,
            &format!("Exact length should not be truncated: got '{}'", exact),
        )?;
        panic_with_log("Exact length should not be truncated", &log);
    }

    // Test long string (should truncate)
    let long = truncate_with_ellipsis("hello world foo bar", 10);
    append_to_log(&log, &format!("Truncated string: '{}'", long))?;

    if !long.ends_with("...") {
        append_to_log(&log, "Long string should end with ellipsis")?;
        panic_with_log("Truncated string should end with ellipsis", &log);
    }

    if long.len() > 10 {
        append_to_log(
            &log,
            &format!("Truncated string length {} exceeds max 10", long.len()),
        )?;
        panic_with_log("Truncated string should not exceed max width", &log);
    }

    // Test very long summary in table format
    let source = create_source_with_tests();
    let workspace = setup_workspace_with_crates(&tmp, &[("test_crate", &source)])?;

    let config = ListConfig::new(Some(workspace.clone()), OutputFormat::Table, false);
    let entries = discover_catalog_entries_from_source(&workspace)?;

    let output = format_output(&entries, &config)?;

    append_to_log(&log, &format!("Table output with truncation:\n{}", output))?;

    // The long summary test has a very long first line, it should be truncated
    // Check that the output contains "..." somewhere (indicating truncation)
    // and does NOT contain the full untruncated summary
    let full_long_summary = "This is a very long summary that should be truncated when displayed in table format because it exceeds the maximum width allowed for the summary column.";

    if output.contains(full_long_summary) {
        append_to_log(&log, "Long summary should be truncated in table output")?;
        panic_with_log("Long summary should be truncated", &log);
    }

    // The truncated version should appear with ellipsis
    if !output.contains("...") {
        append_to_log(&log, "Truncated summary should end with ellipsis")?;
        panic_with_log("Truncated summary should have ellipsis", &log);
    }

    append_to_log(&log, "Summary truncation test: PASSED")?;

    Ok(())
}

// =============================================================================
// Test: Execute List Returns Correct Counts
// =============================================================================

/// Test that execute_list returns correct entry and crate counts.
#[test]
fn test_execute_list_returns_correct_counts() -> Result<()> {
    let tmp = TempDir::new()?;
    let log = unique_log(&tmp, "list-counts");

    append_to_log(&log, "Setting up workspace...")?;

    let source = create_source_with_tests();
    let workspace = setup_workspace_with_crates(&tmp, &[("test_crate", &source)])?;

    let config = ListConfig::new_with_yaml(
        Some(workspace.clone()),
        OutputFormat::Table,
        false,
        FilterConfig::default(),
        None,
    );

    // Note: execute_list writes to stdout, so we mainly check the result
    let result = execute_list(&config)?;

    append_to_log(
        &log,
        &format!(
            "Result: {} entries, {} crates",
            result.entry_count, result.crates_processed
        ),
    )?;

    if result.entry_count != 3 {
        append_to_log(
            &log,
            &format!("Expected 3 entries, got {}", result.entry_count),
        )?;
        panic_with_log("Should have 3 test entries", &log);
    }

    if result.crates_processed != 1 {
        append_to_log(
            &log,
            &format!("Expected 1 crate, got {}", result.crates_processed),
        )?;
        panic_with_log("Should have processed 1 crate", &log);
    }

    append_to_log(&log, "Execute list counts test: PASSED")?;

    Ok(())
}

// =============================================================================
// Test: Empty Workspace Handling
// =============================================================================

/// Test that list handles a workspace without tests gracefully.
#[test]
fn test_list_empty_workspace() -> Result<()> {
    let tmp = TempDir::new()?;
    let log = unique_log(&tmp, "list-empty-workspace");

    append_to_log(&log, "Setting up empty workspace...")?;

    let workspace = setup_workspace_with_crates(&tmp, &[("empty_crate", "pub fn helper() {}")])?;

    let config = ListConfig::new_with_yaml(
        Some(workspace),
        OutputFormat::Table,
        false,
        FilterConfig::default(),
        None,
    );

    let result = execute_list(&config)?;

    if result.entry_count != 0 {
        append_to_log(
            &log,
            &format!("Expected 0 entries, got {}", result.entry_count),
        )?;
        panic_with_log("Empty workspace should have 0 entries", &log);
    }

    if result.crates_processed != 0 {
        append_to_log(
            &log,
            &format!("Expected 0 crates, got {}", result.crates_processed),
        )?;
        panic_with_log("Empty workspace should process 0 crates", &log);
    }

    append_to_log(&log, "Empty workspace test: PASSED")?;

    Ok(())
}

// =============================================================================
// Test: Unsupported Format Error
// =============================================================================

/// Test that unsupported format returns an error.
#[test]
fn test_unsupported_format_error() -> Result<()> {
    let tmp = TempDir::new()?;
    let log = unique_log(&tmp, "unsupported-format");

    append_to_log(&log, "Testing unsupported format...")?;

    let result: Result<OutputFormat, _> = "xml".parse();

    if result.is_ok() {
        append_to_log(&log, "Should fail for unsupported format 'xml'")?;
        panic_with_log("Unsupported format should return error", &log);
    }

    let err = result.unwrap_err();
    let err_str = err.to_string();

    if !err_str.contains("Unsupported output format") {
        append_to_log(
            &log,
            &format!(
                "Error message should mention unsupported format: {}",
                err_str
            ),
        )?;
        panic_with_log("Error should mention unsupported format", &log);
    }

    if !err_str.contains("xml") {
        append_to_log(
            &log,
            &format!("Error message should mention the format: {}", err_str),
        )?;
        panic_with_log("Error should mention the format name", &log);
    }

    append_to_log(&log, "Unsupported format error test: PASSED")?;

    Ok(())
}

// =============================================================================
// Test: Multiple Crates
// =============================================================================

/// Test that list handles multiple crates in the workspace.
#[test]
fn test_list_multiple_crates() -> Result<()> {
    let tmp = TempDir::new()?;
    let log = unique_log(&tmp, "list-multiple-crates");

    append_to_log(&log, "Setting up workspace with multiple crates...")?;

    let crate_a = "/// Test A.\n#[test]\nfn test_a() {}";
    let crate_b = "/// Test B1.\n/// @tag b-tag\n#[test]\nfn test_b1() {}\n\n/// Test B2.\n#[test]\nfn test_b2() {}";
    let workspace = setup_workspace_with_crates(
        &tmp,
        &[("crate_a", crate_a), ("crate_b", crate_b)],
    )?;

    let config = ListConfig::new_with_yaml(
        Some(workspace),
        OutputFormat::Table,
        false,
        FilterConfig::default(),
        None,
    );
    let result = execute_list(&config)?;

    append_to_log(
        &log,
        &format!(
            "Result: {} entries, {} crates",
            result.entry_count, result.crates_processed
        ),
    )?;

    // Should have 3 tests total (1 from crate_a + 2 from crate_b)
    if result.entry_count != 3 {
        append_to_log(
            &log,
            &format!("Expected 3 entries, got {}", result.entry_count),
        )?;
        panic_with_log("Should have 3 tests total", &log);
    }

    if result.crates_processed != 2 {
        append_to_log(
            &log,
            &format!("Expected 2 crates, got {}", result.crates_processed),
        )?;
        panic_with_log("Should process 2 crates", &log);
    }

    append_to_log(&log, "Multiple crates test: PASSED")?;

    Ok(())
}
