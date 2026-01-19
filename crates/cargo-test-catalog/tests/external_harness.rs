// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! External test harness using libtest-mimic for YAML-defined tests.
//!
//! This harness allows nextest (and standard cargo test) to discover and run external tests
//! defined in YAML files. Each YAML test becomes a separate test case that can be filtered,
//! timed, and reported independently.
//!
//! # Purpose
//!
//! The external harness bridges the gap between YAML-based test definitions (which describe
//! commands to execute) and Rust's test infrastructure. This enables:
//!
//! - **Test filtering**: Run specific external tests with `cargo test ext::db_migration`
//! - **Nextest integration**: Full support for nextest's parallel execution and reporting
//! - **Unified test catalog**: External tests appear alongside Rust tests in test reports
//!
//! # Test Naming Convention
//!
//! External tests are prefixed with `ext::` to distinguish them from Rust tests:
//! - `ext::db_migration`
//! - `ext::api_smoke`
//!
//! This allows nextest filtering: `cargo nextest run -E 'test(ext::)'`
//!
//! # Discovery
//!
//! The harness discovers YAML test files from `tests/catalog/` by default.
//! Each `.yml` or `.yaml` file in that directory (recursively) is parsed for test definitions.
//!
//! # Usage
//!
//! ```bash
//! # List all external tests
//! cargo test --test external_harness -- --list
//!
//! # List in terse format (for nextest discovery)
//! cargo test --test external_harness -- --list --format terse
//!
//! # Run all external tests
//! cargo test --test external_harness
//!
//! # Run a specific external test
//! cargo test --test external_harness -- ext::db_migration
//!
//! # With nextest
//! cargo nextest run --test external_harness
//! cargo nextest run -E 'test(ext::)'
//! ```
//!
//! # Implementation Notes
//!
//! This file implements M21 (External Test Harness Scaffold) of the Testing Reforms initiative.
//! Actual test execution is stubbed out; M22 will implement the execution logic.
//!
//! See also:
//! - [libtest-mimic documentation](https://docs.rs/libtest-mimic)
//! - [nextest custom test harness guide](https://nexte.st/book/custom-test-harnesses.html)

use std::path::PathBuf;

use libtest_mimic::{Arguments, Trial};

use cargo_test_catalog::yaml::ExternalTestDefinition;
use cargo_test_catalog::yaml::discovery::{DiscoveryConfig, discover_yaml_tests};

/// Prefix for external test names in the test catalog.
///
/// External tests are named `ext::<id>` to distinguish them from Rust tests and to enable
/// easy filtering with nextest expressions like `test(ext::)`.
const EXTERNAL_TEST_PREFIX: &str = "ext::";

/// Create a libtest-mimic Trial from an external test definition.
///
/// This function converts a YAML test definition into a Trial that can be run by
/// libtest-mimic. The test name follows the `ext::<id>` convention for easy filtering.
///
/// # Arguments
///
/// * `test` - The external test definition from a YAML file.
///
/// # Returns
///
/// A Trial configured with the test name and a stub execution function.
fn create_trial(test: ExternalTestDefinition) -> Trial {
    // Use ext:: prefix for consistent naming and filtering
    let test_name = format!("{}{}", EXTERNAL_TEST_PREFIX, test.id);

    // Clone the test for use in the closure
    let test_clone = test;

    Trial::test(test_name, move || {
        // Stub implementation for M21 - actual execution will be implemented in M22
        //
        // In M22, this will:
        // 1. Execute the command with the specified args, env, and cwd
        // 2. Compare the exit code with expected_exit_code
        // 3. Handle timeouts and capture output
        // 4. Return Ok(()) for success or Err(Failed::from(...)) for failure
        eprintln!(
            "Would execute: {} {}",
            test_clone.command,
            test_clone.args.join(" ")
        );
        eprintln!("  Description: {}", test_clone.description);
        if let Some(timeout) = &test_clone.timeout {
            eprintln!("  Timeout: {}", timeout);
        }
        if let Some(cwd) = &test_clone.cwd {
            eprintln!("  Working directory: {}", cwd);
        }
        if !test_clone.env.is_empty() {
            eprintln!("  Environment variables: {:?}", test_clone.env);
        }
        eprintln!("  Expected exit code: {}", test_clone.expected_exit_code());

        // Stub always succeeds - M22 will implement actual execution
        Ok(())
    })
}

/// Discover YAML tests and convert them to libtest-mimic trials.
///
/// This function searches for YAML test files in the `tests/catalog/` directory
/// (relative to the manifest directory) and converts each test definition into
/// a Trial that can be run by libtest-mimic.
///
/// # Returns
///
/// A vector of Trials, one for each discovered YAML test. If discovery fails,
/// an error is printed and an empty vector is returned (allowing the harness
/// to run without crashing).
fn discover_tests() -> Vec<Trial> {
    // Determine the project root for discovery
    // In tests, CARGO_MANIFEST_DIR points to the crate directory
    let manifest_dir =
        std::env::var("CARGO_MANIFEST_DIR").map(PathBuf::from).unwrap_or_else(|_| {
            // Fall back to current directory if CARGO_MANIFEST_DIR is not set
            // This can happen when running the binary directly
            std::env::current_dir().expect("failed to get current directory")
        });

    // Configure discovery to use the tests/catalog directory
    let config = DiscoveryConfig::default_for_project(manifest_dir);

    // Discover and parse YAML tests
    match discover_yaml_tests(&config) {
        Ok(result) => {
            // Log discovery statistics (only visible with --nocapture or on failure)
            if !result.tests.is_empty() {
                eprintln!("{}", result.summary());
            }

            // Log any warnings from discovery
            for warning in &result.warnings {
                eprintln!("Warning: {}", warning);
            }

            // Convert each test definition to a Trial
            result.tests.into_iter().map(create_trial).collect()
        }
        Err(e) => {
            // Log the error but don't crash - allow the harness to run with zero tests
            // This is important for CI/CD where the catalog directory might not exist yet
            eprintln!("Failed to discover YAML tests: {}", e);
            Vec::new()
        }
    }
}

fn main() {
    // Parse command-line arguments (--list, --test-threads, filters, etc.)
    // libtest-mimic handles all the standard test harness flags
    let args = Arguments::from_args();

    // Discover YAML tests and convert to trials
    let tests = discover_tests();

    // Run the tests using libtest-mimic
    // This handles:
    // - --list: Print test names without running them
    // - --list --format terse: Print just the test names (for nextest)
    // - Test filtering based on positional arguments
    // - Parallel execution control with --test-threads
    // - Result reporting
    libtest_mimic::run(&args, tests).exit();
}

// Unit tests for the harness functions are placed in src/yaml/discovery.rs
// since they need access to the discovery logic which is tested there.
//
// This file is a custom test harness (harness = false) which means the #[cfg(test)]
// module below would run with standard harness, not with this custom harness.
// To avoid confusion, we keep the tests in the library module.
