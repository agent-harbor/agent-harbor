// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `cargo-test-catalog` library - Test catalog building and management for Rust workspaces.
//!
//! This library provides functionality for:
//! - Discovering test functions from Rust source files (default, fast, no nightly required)
//! - Building structured test catalogs from workspace sources
//! - Filtering and querying tests by attributes, module paths, and names
//! - Parsing directive metadata from test documentation comments
//!
//! # Test Discovery
//!
//! The library uses source-based discovery by parsing Rust source files
//! directly using `syn`. This is fast, works offline, and doesn't require
//! nightly Rust.
//!
//! # Modules
//!
//! - [`rust_discovery`] - Source-based test discovery using syn (recommended)
//! - [`test_discovery`] - Shared test metadata and macro matching
//! - [`directives`] - Directive parsing from doc comments (tags, owner, ticket, timeout)
//! - [`catalog`] - Catalog data model with stable unique identifiers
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
//! ## Finding all tests in a workspace (recommended: source discovery)
//!
//! ```no_run
//! use std::path::Path;
//! use cargo_test_catalog::rust_discovery::{discover_tests_from_source, SourceDiscoveryConfig};
//!
//! // Discover tests from source files in a workspace
//! let workspace = Path::new("/path/to/workspace");
//! let config = SourceDiscoveryConfig::default();
//! let tests = discover_tests_from_source(workspace, &config)?;
//!
//! println!("Found {} tests", tests.len());
//! for test in &tests {
//!     print!("  {} ", test.path);
//!     if test.attrs.is_ignored {
//!         print!("[ignored] ");
//!     }
//!     if test.attrs.should_panic {
//!         print!("[should_panic] ");
//!     }
//!     println!("({})", test.attrs.test_macro);
//! }
//! # Ok::<(), anyhow::Error>(())
//! ```
//!
//! ## Getting catalog entries from source (recommended)
//!
//! ```no_run
//! use std::path::Path;
//! use cargo_test_catalog::rust_discovery::discover_catalog_entries_from_source;
//!
//! // Discover tests and convert to catalog entries
//! let workspace = Path::new("/path/to/workspace");
//! let entries = discover_catalog_entries_from_source(workspace)?;
//!
//! for entry in &entries {
//!     println!("{}: {:?}", entry.id, entry.tags);
//! }
//! # Ok::<(), anyhow::Error>(())
//! ```
//!
pub mod catalog;
pub mod config;
pub mod directives;
pub mod execution;
pub mod export;
pub mod filter;
pub mod lint;
pub mod list;
pub mod nextest_filter;
pub mod results;
pub mod rust_discovery;
pub mod test_discovery;
pub mod yaml;
