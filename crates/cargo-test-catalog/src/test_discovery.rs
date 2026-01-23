// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Shared test metadata for source-based discovery.
//!
//! This module defines the data structures used to represent discovered test
//! functions, along with helper types for matching test macros. The types here
//! are intentionally source-agnostic so that discovery implementations can
//! populate them without relying on pre-generated JSON artifacts.

use std::path::PathBuf;

use crate::directives::ParsedDirectives;

/// Default test macros recognized by the test discovery system.
///
/// The order matters for matching: more specific patterns should come first.
pub const DEFAULT_TEST_MACROS: &[&str] = &[
    "tokio::test",
    "async_std::test",
    "rstest",
    "traced_test",
    "test_case",
    "quickcheck",
    "proptest",
    "test",
];

/// Configuration for test macro recognition.
///
/// This allows customizing which macros are recognized as test macros.
#[derive(Debug, Clone)]
pub struct TestMacroConfig {
    /// List of recognized test macro names.
    pub macros: Vec<String>,
}

impl Default for TestMacroConfig {
    fn default() -> Self {
        Self {
            macros: DEFAULT_TEST_MACROS.iter().map(|s| (*s).to_string()).collect(),
        }
    }
}

impl TestMacroConfig {
    /// Create a new configuration with the specified macros.
    ///
    /// # Arguments
    ///
    /// * `macros` - List of test macro names to recognize.
    pub fn new(macros: Vec<String>) -> Self {
        Self { macros }
    }

    /// Add a custom test macro to the configuration.
    ///
    /// The macro is added to the front of the list to ensure it takes
    /// precedence over more generic patterns.
    ///
    /// # Arguments
    ///
    /// * `macro_name` - The macro name to add (e.g., "my_framework::test").
    pub fn add_macro(&mut self, macro_name: &str) {
        self.macros.insert(0, macro_name.to_string());
    }

    /// Check if a macro name is recognized as a test macro.
    ///
    /// Returns the canonical name of the matching macro if found.
    pub fn find_matching_macro(&self, attr_str: &str) -> Option<&str> {
        for macro_name in &self.macros {
            if attr_str.contains(macro_name.as_str()) && is_exact_macro_match(attr_str, macro_name)
            {
                return Some(macro_name.as_str());
            }
        }
        None
    }
}

/// Check if the attribute string is an exact match for the macro name.
fn is_exact_macro_match(attr_str: &str, macro_name: &str) -> bool {
    let trimmed = attr_str
        .trim()
        .trim_start_matches("#[")
        .trim_start_matches('#')
        .trim_start_matches('[')
        .trim();

    if !trimmed.starts_with(macro_name) {
        return false;
    }

    let after_macro = &trimmed[macro_name.len()..];

    after_macro.is_empty()
        || after_macro.starts_with(']')
        || after_macro.starts_with('(')
        || after_macro.starts_with(char::is_whitespace)
}

/// Source location information for a test function.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceLocation {
    /// Path to the source file containing the test.
    pub file: PathBuf,

    /// Line number where the test function starts (1-indexed).
    pub line: u32,
}

/// Test-related attributes extracted from a function.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TestAttrs {
    /// Whether the function has a `#[test]` or equivalent test attribute.
    pub is_test: bool,

    /// Whether the function has the `#[ignore]` attribute.
    pub is_ignored: bool,

    /// Whether the function has the `#[should_panic]` attribute.
    pub should_panic: bool,

    /// The macro that defined this test.
    pub test_macro: String,
}

/// Extracted documentation from a test function.
///
/// This struct contains the parsed documentation comment from a test function,
/// split into a summary line and the full markdown content.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DocComment {
    /// The first non-empty, non-directive line of the doc comment.
    pub summary: Option<String>,

    /// The doc comment content as markdown with directive lines removed.
    pub details_markdown: Option<String>,

    /// The raw documentation string extracted from source.
    pub raw: Option<String>,

    /// Parsed directives extracted from the doc comment.
    pub directives: ParsedDirectives,
}

/// A discovered test function with its metadata.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TestFunction {
    /// The function name (without module path).
    pub name: String,

    /// Full module path to the test function.
    pub path: String,

    /// Source file location if available.
    pub source: Option<SourceLocation>,

    /// Test-related attributes.
    pub attrs: TestAttrs,

    /// Documentation comment extracted from the test function.
    pub docs: DocComment,
}
