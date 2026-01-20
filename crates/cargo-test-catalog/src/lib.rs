// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `cargo-test-catalog` library - Test catalog building and management for Rust workspaces.
//!
//! This library provides functionality for:
//! - Parsing rustdoc JSON output to extract test metadata
//! - Discovering and identifying test functions in parsed JSON
//! - Building structured test catalogs from workspace sources
//! - Filtering and querying tests by attributes, module paths, and names
//! - Parsing directive metadata from test documentation comments
//!
//! # Modules
//!
//! - [`parse`] - JSON parsing for rustdoc output files
//! - [`test_discovery`] - Test function identification and attribute extraction
//! - [`rust_discovery`] - Source-based test discovery using syn (no nightly required)
//! - [`directives`] - Directive parsing from doc comments (tags, owner, ticket, timeout)
//! - [`catalog`] - Catalog data model with stable unique identifiers
//! - [`build`] - Build command implementation (cargo rustdoc invocation)
//! - [`export`] - Export command implementation (catalog JSON generation)
//! - [`lint`] - Linter infrastructure for test catalog validation
//! - [`yaml`] - YAML schema for external test definitions
//! - [`execution`] - External test execution with timeout support
//! - [`nextest_filter`] - Generate nextest filter expressions from catalog queries
//! - [`results`] - Test result reporting in JSON and JUnit XML formats
//!
//! # Usage
//!
//! This crate is primarily used as a cargo subcommand (`cargo test-catalog`), but
//! the library can also be used directly for programmatic access to test catalogs.
//!
//! ## Finding all tests in a workspace
//!
//! ```no_run
//! use std::path::Path;
//! use cargo_test_catalog::parse::parse_all_workspace_json;
//! use cargo_test_catalog::test_discovery::find_all_tests;
//!
//! // Parse all rustdoc JSON files in a workspace
//! let workspace = Path::new("/path/to/workspace");
//! let parsed = parse_all_workspace_json(workspace)?;
//!
//! // Find all test functions in each crate
//! for pc in &parsed {
//!     let tests = find_all_tests(&pc.krate);
//!     println!("Found {} tests in {}", tests.len(), pc.path.display());
//!
//!     for test in &tests {
//!         print!("  {} ", test.path);
//!         if test.attrs.is_ignored {
//!             print!("[ignored] ");
//!         }
//!         if test.attrs.should_panic {
//!             print!("[should_panic] ");
//!         }
//!         println!("({})", test.attrs.test_macro);
//!     }
//! }
//! # Ok::<(), anyhow::Error>(())
//! ```
//!
//! ## Manual test filtering
//!
//! ```no_run
//! use std::path::Path;
//! use cargo_test_catalog::parse::{parse_all_workspace_json, iter_all_items, has_attribute};
//! use rustdoc_types::ItemEnum;
//!
//! // Parse all rustdoc JSON files in a workspace
//! let workspace = Path::new("/path/to/workspace");
//! let parsed = parse_all_workspace_json(workspace)?;
//!
//! // Find all test functions using low-level iteration
//! for pc in &parsed {
//!     let tests: Vec<_> = iter_all_items(&pc.krate)
//!         .filter(|(_, item)| {
//!             matches!(&item.inner, ItemEnum::Function(_)) && has_attribute(item, "test")
//!         })
//!         .collect();
//!
//!     println!("Found {} tests in {}", tests.len(), pc.path.display());
//! }
//! # Ok::<(), anyhow::Error>(())
//! ```

pub mod build;
pub mod catalog;
pub mod config;
pub mod directives;
pub mod execution;
pub mod export;
pub mod filter;
pub mod lint;
pub mod list;
pub mod nextest_filter;
pub mod parse;
pub mod results;
pub mod rust_discovery;
pub mod test_discovery;
pub mod yaml;
