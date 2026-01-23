// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration tests for the filter functionality (Milestone M9).
//!
//! These tests verify that the filter system correctly:
//! - Filters by single tag
//! - Filters by multiple tags with AND semantics
//! - Filters by package name
//! - Filters by target kind only
//! - Filters by target kind and name
//! - Filters by origin type
//! - Combines multiple filters with AND semantics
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

use cargo_test_catalog::catalog::{CatalogEntry, Origin, TestAttrs};
use cargo_test_catalog::export::{ExportConfig, execute_export};
use cargo_test_catalog::filter::{FilterConfig, TargetFilter, apply_filters, parse_origin};
use cargo_test_catalog::list::{DiscoveryMethod, ListConfig, OutputFormat, execute_list};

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
// Test Entry Creation Helpers
// =============================================================================

/// Create a test catalog entry with specified attributes.
fn create_test_entry(
    id: &str,
    package: &str,
    target_kind: &str,
    target_name: &str,
    path: &str,
    tags: Vec<&str>,
    origin: Origin,
) -> CatalogEntry {
    CatalogEntry {
        id: id.to_string(),
        id_hash: None,
        package: package.to_string(),
        target_kind: target_kind.to_string(),
        target_name: target_name.to_string(),
        path: path.to_string(),
        summary: Some(format!("Summary for {}", id)),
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

/// Create a diverse set of test entries for comprehensive filter testing.
fn create_diverse_test_entries() -> Vec<CatalogEntry> {
    vec![
        // Entry 1: smoke tag, pkg_a, lib target, rustdoc origin
        create_test_entry(
            "pkg_a/lib:pkg_a::test_smoke_basic",
            "pkg_a",
            "lib",
            "pkg_a",
            "tests::test_smoke_basic",
            vec!["smoke"],
            Origin::Rustdoc,
        ),
        // Entry 2: smoke + regression tags, pkg_a, lib target, rustdoc origin
        create_test_entry(
            "pkg_a/lib:pkg_a::test_smoke_regression",
            "pkg_a",
            "lib",
            "pkg_a",
            "tests::test_smoke_regression",
            vec!["smoke", "regression"],
            Origin::Rustdoc,
        ),
        // Entry 3: smoke + regression + slow tags, pkg_a, lib target, rustdoc origin
        create_test_entry(
            "pkg_a/lib:pkg_a::test_all_tags",
            "pkg_a",
            "lib",
            "pkg_a",
            "tests::test_all_tags",
            vec!["smoke", "regression", "slow"],
            Origin::Rustdoc,
        ),
        // Entry 4: integration tag, pkg_a, test target (integration), rustdoc origin
        create_test_entry(
            "pkg_a/test:integration::test_api",
            "pkg_a",
            "test",
            "integration",
            "test_api",
            vec!["integration"],
            Origin::Rustdoc,
        ),
        // Entry 5: smoke tag, pkg_b, lib target, rustdoc origin
        create_test_entry(
            "pkg_b/lib:pkg_b::test_b_smoke",
            "pkg_b",
            "lib",
            "pkg_b",
            "tests::test_b_smoke",
            vec!["smoke"],
            Origin::Rustdoc,
        ),
        // Entry 6: smoke tag, pkg_a, test target (crypto_vectors), rustdoc origin
        create_test_entry(
            "pkg_a/test:crypto_vectors::test_sha256",
            "pkg_a",
            "test",
            "crypto_vectors",
            "test_sha256",
            vec!["smoke", "crypto"],
            Origin::Rustdoc,
        ),
        // Entry 7: no tags, pkg_a, lib target, external_yaml origin
        create_test_entry(
            "pkg_a/lib:pkg_a::test_external",
            "pkg_a",
            "lib",
            "pkg_a",
            "tests::test_external",
            vec![],
            Origin::ExternalYaml,
        ),
        // Entry 8: security tag, pkg_c, bin target (my_app), rustdoc origin
        create_test_entry(
            "pkg_c/bin:my_app::test_cli",
            "pkg_c",
            "bin",
            "my_app",
            "tests::test_cli",
            vec!["security"],
            Origin::Rustdoc,
        ),
    ]
}

// =============================================================================
// Test: Filter by Single Tag
// =============================================================================

/// Test that filtering by a single tag correctly returns only entries with that tag.
///
/// Verifies:
/// - Entries with the specified tag are included
/// - Entries without the specified tag are excluded
#[test]
fn test_filter_by_single_tag() -> Result<()> {
    let tmp = TempDir::new()?;
    let log = unique_log(&tmp, "filter-single-tag");

    append_to_log(&log, "Testing filter by single tag...")?;

    let entries = create_diverse_test_entries();
    append_to_log(&log, &format!("Created {} test entries", entries.len()))?;

    let config = FilterConfig {
        tags: vec!["smoke".to_string()],
        ..Default::default()
    };

    let filtered = apply_filters(&entries, &config);

    append_to_log(
        &log,
        &format!("Filtered {} entries with tag 'smoke'", filtered.len()),
    )?;

    // Entries 1, 2, 3, 5, 6 have the "smoke" tag
    if filtered.len() != 5 {
        append_to_log(
            &log,
            &format!(
                "Expected 5 entries with 'smoke' tag, got {}",
                filtered.len()
            ),
        )?;
        for e in &filtered {
            append_to_log(&log, &format!("  - {}: {:?}", e.id, e.tags))?;
        }
        panic_with_log("Filter by single tag returned wrong count", &log);
    }

    // Verify all filtered entries have the smoke tag
    for entry in &filtered {
        if !entry.tags.contains(&"smoke".to_string()) {
            append_to_log(
                &log,
                &format!("Entry {} does not have 'smoke' tag", entry.id),
            )?;
            panic_with_log("Filtered entry missing expected tag", &log);
        }
    }

    append_to_log(&log, "Filter by single tag test: PASSED")?;

    Ok(())
}

// =============================================================================
// Test: Filter by Multiple Tags (AND Semantics)
// =============================================================================

/// Test that filtering by multiple tags uses AND semantics.
///
/// Verifies:
/// - Only entries with ALL specified tags are included
/// - Entries missing any of the specified tags are excluded
#[test]
fn test_filter_by_multiple_tags_and_semantics() -> Result<()> {
    let tmp = TempDir::new()?;
    let log = unique_log(&tmp, "filter-multiple-tags-and");

    append_to_log(&log, "Testing filter by multiple tags (AND semantics)...")?;

    let entries = create_diverse_test_entries();

    // Filter requires BOTH "smoke" AND "regression" tags
    let config = FilterConfig {
        tags: vec!["smoke".to_string(), "regression".to_string()],
        ..Default::default()
    };

    let filtered = apply_filters(&entries, &config);

    append_to_log(
        &log,
        &format!(
            "Filtered {} entries with tags 'smoke' AND 'regression'",
            filtered.len()
        ),
    )?;

    // Only entries 2 and 3 have BOTH "smoke" AND "regression" tags
    if filtered.len() != 2 {
        append_to_log(
            &log,
            &format!(
                "Expected 2 entries with both 'smoke' and 'regression', got {}",
                filtered.len()
            ),
        )?;
        for e in &filtered {
            append_to_log(&log, &format!("  - {}: {:?}", e.id, e.tags))?;
        }
        panic_with_log("Filter by multiple tags returned wrong count", &log);
    }

    // Verify all filtered entries have both tags
    for entry in &filtered {
        if !entry.tags.contains(&"smoke".to_string())
            || !entry.tags.contains(&"regression".to_string())
        {
            append_to_log(
                &log,
                &format!("Entry {} missing expected tags: {:?}", entry.id, entry.tags),
            )?;
            panic_with_log("Filtered entry missing expected tags", &log);
        }
    }

    append_to_log(&log, "Filter by multiple tags (AND) test: PASSED")?;

    Ok(())
}

// =============================================================================
// Test: Filter by Package
// =============================================================================

/// Test that filtering by package name correctly returns only entries from that package.
///
/// Verifies:
/// - Entries from the specified package are included
/// - Entries from other packages are excluded
#[test]
fn test_filter_by_package() -> Result<()> {
    let tmp = TempDir::new()?;
    let log = unique_log(&tmp, "filter-by-package");

    append_to_log(&log, "Testing filter by package name...")?;

    let entries = create_diverse_test_entries();

    let config = FilterConfig {
        package: Some("pkg_a".to_string()),
        ..Default::default()
    };

    let filtered = apply_filters(&entries, &config);

    append_to_log(
        &log,
        &format!("Filtered {} entries from package 'pkg_a'", filtered.len()),
    )?;

    // Entries 1, 2, 3, 4, 6, 7 are from pkg_a
    if filtered.len() != 6 {
        append_to_log(
            &log,
            &format!("Expected 6 entries from 'pkg_a', got {}", filtered.len()),
        )?;
        for e in &filtered {
            append_to_log(&log, &format!("  - {}: package={}", e.id, e.package))?;
        }
        panic_with_log("Filter by package returned wrong count", &log);
    }

    // Verify all filtered entries are from pkg_a
    for entry in &filtered {
        if entry.package != "pkg_a" {
            append_to_log(
                &log,
                &format!(
                    "Entry {} is from package '{}', not 'pkg_a'",
                    entry.id, entry.package
                ),
            )?;
            panic_with_log("Filtered entry from wrong package", &log);
        }
    }

    append_to_log(&log, "Filter by package test: PASSED")?;

    Ok(())
}

// =============================================================================
// Test: Filter by Target Kind
// =============================================================================

/// Test that filtering by target kind (without name) correctly returns entries.
///
/// Verifies:
/// - Entries with the specified target kind are included
/// - Entries with other target kinds are excluded
#[test]
fn test_filter_by_target_kind() -> Result<()> {
    let tmp = TempDir::new()?;
    let log = unique_log(&tmp, "filter-by-target-kind");

    append_to_log(&log, "Testing filter by target kind...")?;

    let entries = create_diverse_test_entries();

    let config = FilterConfig {
        target: Some(TargetFilter {
            kind: "test".to_string(),
            name: None,
        }),
        ..Default::default()
    };

    let filtered = apply_filters(&entries, &config);

    append_to_log(
        &log,
        &format!(
            "Filtered {} entries with target kind 'test'",
            filtered.len()
        ),
    )?;

    // Entries 4 and 6 have target_kind "test"
    if filtered.len() != 2 {
        append_to_log(
            &log,
            &format!(
                "Expected 2 entries with target kind 'test', got {}",
                filtered.len()
            ),
        )?;
        for e in &filtered {
            append_to_log(
                &log,
                &format!("  - {}: target_kind={}", e.id, e.target_kind),
            )?;
        }
        panic_with_log("Filter by target kind returned wrong count", &log);
    }

    // Verify all filtered entries have target_kind "test"
    for entry in &filtered {
        if entry.target_kind != "test" {
            append_to_log(
                &log,
                &format!(
                    "Entry {} has target_kind '{}', not 'test'",
                    entry.id, entry.target_kind
                ),
            )?;
            panic_with_log("Filtered entry has wrong target kind", &log);
        }
    }

    append_to_log(&log, "Filter by target kind test: PASSED")?;

    Ok(())
}

// =============================================================================
// Test: Filter by Target Kind and Name
// =============================================================================

/// Test that filtering by target kind:name correctly returns only matching entries.
///
/// Verifies:
/// - Only entries with both matching kind and name are included
/// - Entries with matching kind but different name are excluded
#[test]
fn test_filter_by_target_kind_and_name() -> Result<()> {
    let tmp = TempDir::new()?;
    let log = unique_log(&tmp, "filter-by-target-kind-name");

    append_to_log(&log, "Testing filter by target kind:name...")?;

    let entries = create_diverse_test_entries();

    let config = FilterConfig {
        target: Some(TargetFilter {
            kind: "test".to_string(),
            name: Some("crypto_vectors".to_string()),
        }),
        ..Default::default()
    };

    let filtered = apply_filters(&entries, &config);

    append_to_log(
        &log,
        &format!(
            "Filtered {} entries with target 'test:crypto_vectors'",
            filtered.len()
        ),
    )?;

    // Only entry 6 has target_kind "test" and target_name "crypto_vectors"
    if filtered.len() != 1 {
        append_to_log(
            &log,
            &format!(
                "Expected 1 entry with target 'test:crypto_vectors', got {}",
                filtered.len()
            ),
        )?;
        for e in &filtered {
            append_to_log(
                &log,
                &format!("  - {}: {}:{}", e.id, e.target_kind, e.target_name),
            )?;
        }
        panic_with_log("Filter by target kind:name returned wrong count", &log);
    }

    let entry = &filtered[0];
    if entry.target_kind != "test" || entry.target_name != "crypto_vectors" {
        append_to_log(
            &log,
            &format!(
                "Entry has wrong target: {}:{}",
                entry.target_kind, entry.target_name
            ),
        )?;
        panic_with_log("Filtered entry has wrong target", &log);
    }

    append_to_log(&log, "Filter by target kind:name test: PASSED")?;

    Ok(())
}

// =============================================================================
// Test: Filter by Origin
// =============================================================================

/// Test that filtering by origin correctly returns only entries from that origin.
///
/// Verifies:
/// - Entries with the specified origin are included
/// - Entries with other origins are excluded
#[test]
fn test_filter_by_origin() -> Result<()> {
    let tmp = TempDir::new()?;
    let log = unique_log(&tmp, "filter-by-origin");

    append_to_log(&log, "Testing filter by origin...")?;

    let entries = create_diverse_test_entries();

    // Test filtering by external_yaml origin
    let config = FilterConfig {
        origin: Some(Origin::ExternalYaml),
        ..Default::default()
    };

    let filtered = apply_filters(&entries, &config);

    append_to_log(
        &log,
        &format!(
            "Filtered {} entries with origin 'external_yaml'",
            filtered.len()
        ),
    )?;

    // Only entry 7 has origin ExternalYaml
    if filtered.len() != 1 {
        append_to_log(
            &log,
            &format!(
                "Expected 1 entry with origin 'external_yaml', got {}",
                filtered.len()
            ),
        )?;
        for e in &filtered {
            append_to_log(&log, &format!("  - {}: origin={:?}", e.id, e.origin))?;
        }
        panic_with_log("Filter by origin returned wrong count", &log);
    }

    if filtered[0].origin != Origin::ExternalYaml {
        append_to_log(&log, "Filtered entry has wrong origin")?;
        panic_with_log("Filtered entry has wrong origin", &log);
    }

    // Also test filtering by rustdoc origin
    let config_rustdoc = FilterConfig {
        origin: Some(Origin::Rustdoc),
        ..Default::default()
    };

    let filtered_rustdoc = apply_filters(&entries, &config_rustdoc);

    // 7 entries have origin Rustdoc (all except entry 7)
    if filtered_rustdoc.len() != 7 {
        append_to_log(
            &log,
            &format!(
                "Expected 7 entries with origin 'rustdoc', got {}",
                filtered_rustdoc.len()
            ),
        )?;
        panic_with_log("Filter by rustdoc origin returned wrong count", &log);
    }

    append_to_log(&log, "Filter by origin test: PASSED")?;

    Ok(())
}

// =============================================================================
// Test: Filters Combine with AND Semantics
// =============================================================================

/// Test that multiple filter criteria combine with AND semantics.
///
/// Verifies:
/// - Entry must match ALL specified filters to be included
/// - Entry matching only some filters is excluded
#[test]
fn test_filters_combine_with_and_semantics() -> Result<()> {
    let tmp = TempDir::new()?;
    let log = unique_log(&tmp, "filter-combined-and");

    append_to_log(&log, "Testing combined filters with AND semantics...")?;

    let entries = create_diverse_test_entries();

    // Filter: package=pkg_a AND tag=smoke AND target_kind=lib AND origin=rustdoc
    let config = FilterConfig {
        tags: vec!["smoke".to_string()],
        package: Some("pkg_a".to_string()),
        target: Some(TargetFilter {
            kind: "lib".to_string(),
            name: None,
        }),
        origin: Some(Origin::Rustdoc),
    };

    let filtered = apply_filters(&entries, &config);

    append_to_log(
        &log,
        &format!("Filtered {} entries with all criteria", filtered.len()),
    )?;

    // Entries 1, 2, 3 match all criteria:
    // - package=pkg_a: entries 1, 2, 3, 4, 6, 7
    // - tag=smoke: entries 1, 2, 3, 6
    // - target_kind=lib: entries 1, 2, 3, 7
    // - origin=rustdoc: entries 1, 2, 3, 4, 5, 6, 8
    // Intersection: entries 1, 2, 3
    if filtered.len() != 3 {
        append_to_log(
            &log,
            &format!(
                "Expected 3 entries matching all criteria, got {}",
                filtered.len()
            ),
        )?;
        for e in &filtered {
            append_to_log(
                &log,
                &format!(
                    "  - {}: pkg={}, kind={}, tags={:?}, origin={:?}",
                    e.id, e.package, e.target_kind, e.tags, e.origin
                ),
            )?;
        }
        panic_with_log("Combined filters returned wrong count", &log);
    }

    // Verify all filtered entries match all criteria
    for entry in &filtered {
        if entry.package != "pkg_a" {
            append_to_log(&log, &format!("Entry {} has wrong package", entry.id))?;
            panic_with_log("Entry has wrong package", &log);
        }
        if !entry.tags.contains(&"smoke".to_string()) {
            append_to_log(&log, &format!("Entry {} missing 'smoke' tag", entry.id))?;
            panic_with_log("Entry missing required tag", &log);
        }
        if entry.target_kind != "lib" {
            append_to_log(&log, &format!("Entry {} has wrong target kind", entry.id))?;
            panic_with_log("Entry has wrong target kind", &log);
        }
        if entry.origin != Origin::Rustdoc {
            append_to_log(&log, &format!("Entry {} has wrong origin", entry.id))?;
            panic_with_log("Entry has wrong origin", &log);
        }
    }

    append_to_log(&log, "Combined filters (AND) test: PASSED")?;

    Ok(())
}

// =============================================================================
// Test: TargetFilter Parsing
// =============================================================================

/// Test that TargetFilter::parse correctly handles various input formats.
#[test]
fn test_target_filter_parsing() -> Result<()> {
    let tmp = TempDir::new()?;
    let log = unique_log(&tmp, "target-filter-parsing");

    append_to_log(&log, "Testing TargetFilter parsing...")?;

    // Test kind-only parsing
    let kind_only = TargetFilter::parse("test")?;
    if kind_only.kind != "test" || kind_only.name.is_some() {
        append_to_log(&log, &format!("Kind-only parsing failed: {:?}", kind_only))?;
        panic_with_log("Kind-only parsing incorrect", &log);
    }

    // Test kind:name parsing
    let kind_name = TargetFilter::parse("test:crypto_vectors")?;
    if kind_name.kind != "test" || kind_name.name != Some("crypto_vectors".to_string()) {
        append_to_log(&log, &format!("Kind:name parsing failed: {:?}", kind_name))?;
        panic_with_log("Kind:name parsing incorrect", &log);
    }

    // Test whitespace handling
    let trimmed = TargetFilter::parse("  lib  ")?;
    if trimmed.kind != "lib" {
        append_to_log(&log, "Whitespace trimming failed")?;
        panic_with_log("Whitespace not trimmed correctly", &log);
    }

    // Test error cases
    if TargetFilter::parse("").is_ok() {
        append_to_log(&log, "Empty string should fail")?;
        panic_with_log("Empty string should return error", &log);
    }

    if TargetFilter::parse(":name").is_ok() {
        append_to_log(&log, "Empty kind should fail")?;
        panic_with_log("Empty kind should return error", &log);
    }

    if TargetFilter::parse("test:").is_ok() {
        append_to_log(&log, "Empty name after colon should fail")?;
        panic_with_log("Empty name after colon should return error", &log);
    }

    append_to_log(&log, "TargetFilter parsing test: PASSED")?;

    Ok(())
}

// =============================================================================
// Test: Origin Parsing
// =============================================================================

/// Test that parse_origin correctly handles various input formats.
#[test]
fn test_origin_parsing() -> Result<()> {
    let tmp = TempDir::new()?;
    let log = unique_log(&tmp, "origin-parsing");

    append_to_log(&log, "Testing origin parsing...")?;

    // Test valid origins
    if parse_origin("rustdoc")? != Origin::Rustdoc {
        panic_with_log("Failed to parse 'rustdoc'", &log);
    }

    if parse_origin("RUSTDOC")? != Origin::Rustdoc {
        panic_with_log("Failed to parse 'RUSTDOC' (case insensitive)", &log);
    }

    if parse_origin("external_yaml")? != Origin::ExternalYaml {
        panic_with_log("Failed to parse 'external_yaml'", &log);
    }

    if parse_origin("EXTERNAL_YAML")? != Origin::ExternalYaml {
        panic_with_log("Failed to parse 'EXTERNAL_YAML' (case insensitive)", &log);
    }

    // Test invalid origin
    let invalid_result = parse_origin("invalid");
    if invalid_result.is_ok() {
        append_to_log(&log, "Invalid origin should fail")?;
        panic_with_log("Invalid origin should return error", &log);
    }

    let err_msg = invalid_result.unwrap_err().to_string();
    if !err_msg.contains("Unknown origin") {
        append_to_log(&log, &format!("Unexpected error message: {}", err_msg))?;
        panic_with_log("Error message should mention 'Unknown origin'", &log);
    }

    append_to_log(&log, "Origin parsing test: PASSED")?;

    Ok(())
}

// =============================================================================
// Test: FilterConfig from CLI Args
// =============================================================================

/// Test that FilterConfig::from_cli_args correctly builds configuration.
#[test]
fn test_filter_config_from_cli_args() -> Result<()> {
    let tmp = TempDir::new()?;
    let log = unique_log(&tmp, "filter-config-cli-args");

    append_to_log(&log, "Testing FilterConfig::from_cli_args...")?;

    // Test with all arguments
    let config = FilterConfig::from_cli_args(
        vec!["smoke".to_string(), "regression".to_string()],
        Some("my_crate".to_string()),
        Some("test:integration".to_string()),
        Some("rustdoc".to_string()),
    )?;

    if config.tags != vec!["smoke".to_string(), "regression".to_string()] {
        panic_with_log("Tags not set correctly", &log);
    }

    if config.package != Some("my_crate".to_string()) {
        panic_with_log("Package not set correctly", &log);
    }

    if config.target.is_none() {
        panic_with_log("Target should be set", &log);
    }

    let target = config.target.as_ref().unwrap();
    if target.kind != "test" || target.name != Some("integration".to_string()) {
        panic_with_log("Target not parsed correctly", &log);
    }

    if config.origin != Some(Origin::Rustdoc) {
        panic_with_log("Origin not set correctly", &log);
    }

    // Test with no arguments
    let empty_config = FilterConfig::from_cli_args(vec![], None, None, None)?;

    if empty_config.has_filters() {
        panic_with_log("Empty config should have no filters", &log);
    }

    // Test with invalid target
    let invalid_target = FilterConfig::from_cli_args(vec![], None, Some("test:".to_string()), None);

    if invalid_target.is_ok() {
        panic_with_log("Invalid target should return error", &log);
    }

    // Test with invalid origin
    let invalid_origin =
        FilterConfig::from_cli_args(vec![], None, None, Some("invalid".to_string()));

    if invalid_origin.is_ok() {
        panic_with_log("Invalid origin should return error", &log);
    }

    append_to_log(&log, "FilterConfig from CLI args test: PASSED")?;

    Ok(())
}

// =============================================================================
// Test: No Filters Returns All Entries
// =============================================================================

/// Test that when no filters are configured, all entries are returned.
#[test]
fn test_no_filters_returns_all() -> Result<()> {
    let tmp = TempDir::new()?;
    let log = unique_log(&tmp, "no-filters-all-entries");

    append_to_log(&log, "Testing that no filters returns all entries...")?;

    let entries = create_diverse_test_entries();
    let original_count = entries.len();

    let config = FilterConfig::default();
    let filtered = apply_filters(&entries, &config);

    if filtered.len() != original_count {
        append_to_log(
            &log,
            &format!(
                "Expected {} entries (all), got {}",
                original_count,
                filtered.len()
            ),
        )?;
        panic_with_log("No filters should return all entries", &log);
    }

    append_to_log(&log, "No filters returns all entries test: PASSED")?;

    Ok(())
}

// =============================================================================
// Test: No Matches Returns Empty
// =============================================================================

/// Test that when no entries match the filter, an empty vec is returned.
#[test]
fn test_no_matches_returns_empty() -> Result<()> {
    let tmp = TempDir::new()?;
    let log = unique_log(&tmp, "no-matches-empty");

    append_to_log(&log, "Testing that no matches returns empty vec...")?;

    let entries = create_diverse_test_entries();

    let config = FilterConfig {
        tags: vec!["nonexistent_tag".to_string()],
        ..Default::default()
    };

    let filtered = apply_filters(&entries, &config);

    if !filtered.is_empty() {
        append_to_log(&log, &format!("Expected 0 entries, got {}", filtered.len()))?;
        panic_with_log("No matches should return empty vec", &log);
    }

    append_to_log(&log, "No matches returns empty test: PASSED")?;

    Ok(())
}

// =============================================================================
// Fixture Creation Helpers for Integration Tests
// =============================================================================

/// Create a rustdoc JSON fixture with diverse tests for filter integration testing.
fn create_rustdoc_json_with_diverse_tests() -> String {
    serde_json::json!({
        "root": 0,
        "crate_version": "0.1.0",
        "includes_private": true,
        "index": {
            "0": {
                "id": 0,
                "crate_id": 0,
                "name": "filter_test_crate",
                "span": null,
                "visibility": "public",
                "docs": "Test crate for filter integration testing.",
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
                "name": "test_smoke_only",
                "span": { "filename": "src/lib.rs", "begin": [10, 1], "end": [15, 2] },
                "visibility": "default",
                "docs": "Test with smoke tag only.\n@tag smoke",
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
                "name": "test_smoke_regression",
                "span": { "filename": "src/lib.rs", "begin": [20, 1], "end": [25, 2] },
                "visibility": "default",
                "docs": "Test with smoke and regression tags.\n@tag smoke\n@tag regression",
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
            "3": {
                "id": 3,
                "crate_id": 0,
                "name": "test_integration_only",
                "span": { "filename": "src/lib.rs", "begin": [30, 1], "end": [35, 2] },
                "visibility": "default",
                "docs": "Test with integration tag only.\n@tag integration",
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
            "4": {
                "id": 4,
                "crate_id": 0,
                "name": "test_no_tags",
                "span": { "filename": "src/lib.rs", "begin": [40, 1], "end": [45, 2] },
                "visibility": "default",
                "docs": "Test without any tags.",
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
            "0": { "crate_id": 0, "path": ["filter_test_crate"], "kind": "module" },
            "1": { "crate_id": 0, "path": ["filter_test_crate", "test_smoke_only"], "kind": "function" },
            "2": { "crate_id": 0, "path": ["filter_test_crate", "test_smoke_regression"], "kind": "function" },
            "3": { "crate_id": 0, "path": ["filter_test_crate", "test_integration_only"], "kind": "function" },
            "4": { "crate_id": 0, "path": ["filter_test_crate", "test_no_tags"], "kind": "function" }
        },
        "external_crates": {},
        "target": { "triple": "x86_64-unknown-linux-gnu", "target_features": [] },
        "format_version": 36
    })
    .to_string()
}

/// Set up a workspace with rustdoc JSON fixtures in target/doc/.
fn setup_workspace_with_fixtures(tmp: &TempDir, fixtures: &[(&str, &str)]) -> Result<PathBuf> {
    let workspace = tmp.path().to_path_buf();
    let doc_dir = workspace.join("target").join("doc");
    fs::create_dir_all(&doc_dir)?;

    for (name, content) in fixtures {
        fs::write(doc_dir.join(name), content)?;
    }

    Ok(workspace)
}

// =============================================================================
// Test: List Command with Tag Filter
// =============================================================================

/// Test that the list command correctly filters by tag.
#[test]
fn test_list_command_with_tag_filter() -> Result<()> {
    let tmp = TempDir::new()?;
    let log = unique_log(&tmp, "list-tag-filter");

    append_to_log(&log, "Testing list command with tag filter...")?;

    let json_content = create_rustdoc_json_with_diverse_tests();
    let workspace =
        setup_workspace_with_fixtures(&tmp, &[("filter_test_crate.json", &json_content)])?;

    // Filter by smoke tag
    let filter_config = FilterConfig {
        tags: vec!["smoke".to_string()],
        ..Default::default()
    };

    let config = ListConfig::new_with_discovery(
        Some(workspace),
        OutputFormat::Table,
        false,
        filter_config,
        None,
        DiscoveryMethod::Rustdoc,
    );

    let result = execute_list(&config)?;

    append_to_log(&log, &format!("Listed {} entries", result.entry_count))?;

    // Should have 2 entries with smoke tag
    if result.entry_count != 2 {
        append_to_log(
            &log,
            &format!(
                "Expected 2 entries with smoke tag, got {}",
                result.entry_count
            ),
        )?;
        panic_with_log("List with tag filter returned wrong count", &log);
    }

    append_to_log(&log, "List command with tag filter test: PASSED")?;

    Ok(())
}

// =============================================================================
// Test: Export Command with Tag Filter
// =============================================================================

/// Test that the export command correctly filters by tag.
#[test]
fn test_export_command_with_tag_filter() -> Result<()> {
    let tmp = TempDir::new()?;
    let log = unique_log(&tmp, "export-tag-filter");

    append_to_log(&log, "Testing export command with tag filter...")?;

    let json_content = create_rustdoc_json_with_diverse_tests();
    let workspace =
        setup_workspace_with_fixtures(&tmp, &[("filter_test_crate.json", &json_content)])?;

    let output_path = tmp.path().join("filtered_catalog.json");

    // Filter by smoke tag
    let filter_config = FilterConfig {
        tags: vec!["smoke".to_string()],
        ..Default::default()
    };

    let config = ExportConfig::new_with_discovery(
        Some(workspace),
        Some(output_path.clone()),
        "json".to_string(),
        None,
        filter_config,
        None,
        DiscoveryMethod::Rustdoc,
    );

    let result = execute_export(&config)?;

    append_to_log(&log, &format!("Exported {} entries", result.entry_count))?;

    // Should have 2 entries with smoke tag
    if result.entry_count != 2 {
        append_to_log(
            &log,
            &format!(
                "Expected 2 entries with smoke tag, got {}",
                result.entry_count
            ),
        )?;
        panic_with_log("Export with tag filter returned wrong count", &log);
    }

    // Verify the exported catalog
    let content = fs::read_to_string(&output_path)?;
    let catalog: cargo_test_catalog::catalog::Catalog = serde_json::from_str(&content)?;

    for entry in &catalog.entries {
        if !entry.tags.contains(&"smoke".to_string()) {
            append_to_log(
                &log,
                &format!("Entry {} missing smoke tag: {:?}", entry.id, entry.tags),
            )?;
            panic_with_log("Exported entry missing required tag", &log);
        }
    }

    append_to_log(&log, "Export command with tag filter test: PASSED")?;

    Ok(())
}

// =============================================================================
// Test: List Command with Multiple Tag Filter (AND Semantics)
// =============================================================================

/// Test that the list command correctly filters by multiple tags with AND semantics.
#[test]
fn test_list_command_with_multiple_tags_and() -> Result<()> {
    let tmp = TempDir::new()?;
    let log = unique_log(&tmp, "list-multiple-tags-and");

    append_to_log(&log, "Testing list command with multiple tags (AND)...")?;

    let json_content = create_rustdoc_json_with_diverse_tests();
    let workspace =
        setup_workspace_with_fixtures(&tmp, &[("filter_test_crate.json", &json_content)])?;

    // Filter by smoke AND regression tags
    let filter_config = FilterConfig {
        tags: vec!["smoke".to_string(), "regression".to_string()],
        ..Default::default()
    };

    let config = ListConfig::new_with_discovery(
        Some(workspace),
        OutputFormat::Table,
        false,
        filter_config,
        None,
        DiscoveryMethod::Rustdoc,
    );

    let result = execute_list(&config)?;

    append_to_log(&log, &format!("Listed {} entries", result.entry_count))?;

    // Should have 1 entry with both smoke AND regression tags
    if result.entry_count != 1 {
        append_to_log(
            &log,
            &format!(
                "Expected 1 entry with smoke AND regression tags, got {}",
                result.entry_count
            ),
        )?;
        panic_with_log("List with multiple tags returned wrong count", &log);
    }

    append_to_log(&log, "List command with multiple tags (AND) test: PASSED")?;

    Ok(())
}

// =============================================================================
// Test: Export Command with Package Filter
// =============================================================================

/// Test that the export command correctly filters by package.
#[test]
fn test_export_command_with_package_filter() -> Result<()> {
    let tmp = TempDir::new()?;
    let log = unique_log(&tmp, "export-package-filter");

    append_to_log(&log, "Testing export command with package filter...")?;

    // Create two crate fixtures
    let crate_a = create_rustdoc_json_with_diverse_tests();
    let crate_b = serde_json::json!({
        "root": 0,
        "crate_version": "0.1.0",
        "includes_private": true,
        "index": {
            "0": {
                "id": 0,
                "crate_id": 0,
                "name": "other_crate",
                "span": null,
                "visibility": "public",
                "docs": "Another test crate.",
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
                "name": "test_other",
                "span": null,
                "visibility": "default",
                "docs": "Test in other crate.\n@tag smoke",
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
            "0": { "crate_id": 0, "path": ["other_crate"], "kind": "module" },
            "1": { "crate_id": 0, "path": ["other_crate", "test_other"], "kind": "function" }
        },
        "external_crates": {},
        "target": { "triple": "x86_64-unknown-linux-gnu", "target_features": [] },
        "format_version": 36
    }).to_string();

    let workspace = setup_workspace_with_fixtures(
        &tmp,
        &[
            ("filter_test_crate.json", &crate_a),
            ("other_crate.json", &crate_b),
        ],
    )?;

    let output_path = tmp.path().join("filtered_catalog.json");

    // Filter by filter_test_crate package
    let filter_config = FilterConfig {
        package: Some("filter_test_crate".to_string()),
        ..Default::default()
    };

    let config = ExportConfig::new_with_discovery(
        Some(workspace),
        Some(output_path.clone()),
        "json".to_string(),
        None,
        filter_config,
        None,
        DiscoveryMethod::Rustdoc,
    );

    let result = execute_export(&config)?;

    append_to_log(&log, &format!("Exported {} entries", result.entry_count))?;

    // Should have 4 entries from filter_test_crate only
    if result.entry_count != 4 {
        append_to_log(
            &log,
            &format!(
                "Expected 4 entries from filter_test_crate, got {}",
                result.entry_count
            ),
        )?;
        panic_with_log("Export with package filter returned wrong count", &log);
    }

    // Verify all entries are from filter_test_crate
    let content = fs::read_to_string(&output_path)?;
    let catalog: cargo_test_catalog::catalog::Catalog = serde_json::from_str(&content)?;

    for entry in &catalog.entries {
        if entry.package != "filter_test_crate" {
            append_to_log(
                &log,
                &format!(
                    "Entry {} is from package '{}', not 'filter_test_crate'",
                    entry.id, entry.package
                ),
            )?;
            panic_with_log("Exported entry from wrong package", &log);
        }
    }

    append_to_log(&log, "Export command with package filter test: PASSED")?;

    Ok(())
}
