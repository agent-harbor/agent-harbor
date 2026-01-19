// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `cargo-test-catalog` library - Test catalog building and management for Rust workspaces.
//!
//! This library provides functionality for:
//! - Parsing rustdoc JSON output to extract test metadata
//! - Building structured test catalogs from workspace sources
//! - Filtering and querying tests by attributes, module paths, and names
//!
//! # Modules
//!
//! - [`parse`] - JSON parsing for rustdoc output files
//! - [`build`] - Build command implementation (cargo rustdoc invocation)
//!
//! # Usage
//!
//! This crate is primarily used as a cargo subcommand (`cargo test-catalog`), but
//! the library can also be used directly for programmatic access to test catalogs.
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
//! // Find all test functions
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
pub mod parse;
