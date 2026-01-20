// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Test discovery module for identifying test functions in rustdoc JSON output.
//!
//! This module provides functionality to identify and extract test functions from
//! parsed rustdoc JSON data. It supports:
//!
//! - Standard `#[test]` attribute
//! - Async test macros like `#[tokio::test]` and `#[async_std::test]`
//! - Parameterized test frameworks like `#[rstest]`
//! - Test modifiers like `#[ignore]` and `#[should_panic]`
//!
//! # Usage
//!
//! ```no_run
//! use cargo_test_catalog::parse::parse_rustdoc_json;
//! use cargo_test_catalog::test_discovery::{find_all_tests, is_test_function};
//! use std::path::Path;
//!
//! let krate = parse_rustdoc_json(Path::new("target/doc/my_crate.json"))?;
//!
//! // Find all test functions in the crate
//! let tests = find_all_tests(&krate);
//! for test in &tests {
//!     println!("Test: {} at {}", test.name, test.path);
//!     if test.attrs.is_ignored {
//!         println!("  (ignored)");
//!     }
//! }
//! # Ok::<(), anyhow::Error>(())
//! ```
//!
//! # Test Macro Configuration
//!
//! The list of recognized test macros can be extended via [`TestMacroConfig`].
//! By default, the following macros are recognized:
//!
//! - `test` - Standard Rust test attribute
//! - `tokio::test` - Tokio async runtime test macro
//! - `async_std::test` - async-std runtime test macro
//! - `rstest` - Parameterized test framework
//!
//! # References
//!
//! - [Rust test attributes](https://doc.rust-lang.org/reference/attributes/testing.html)
//! - [Tokio test macro](https://docs.rs/tokio/latest/tokio/attr.test.html)
//! - [rstest crate](https://docs.rs/rstest/)

use std::path::PathBuf;

use rustdoc_types::{Attribute, Crate, Id, Item, ItemEnum};

use crate::directives::{ParsedDirectives, parse_directives};

/// Default test macros recognized by the test discovery system.
///
/// These are the most common test macros used in the Rust ecosystem.
/// The order matters for matching: more specific patterns should come first.
/// Note: Macros like `serial_test::serial` and `serial_test::file_serial` are
/// modifiers used alongside test macros, not test macros themselves.
pub const DEFAULT_TEST_MACROS: &[&str] = &[
    "tokio::test",     // Tokio async test macro
    "async_std::test", // async-std test macro
    "rstest",          // Parameterized test framework
    "traced_test",     // tracing-test for log capture
    "test_case",       // Parametric test case macro
    "quickcheck",      // Property-based testing
    "proptest",        // Property-based testing
    "test",            // Standard Rust test attribute (must be last to avoid false positives)
];

/// Configuration for test macro recognition.
///
/// This allows customizing which macros are recognized as test macros.
/// The default configuration includes standard test macros and common
/// async test frameworks.
///
/// # Example
///
/// ```
/// use cargo_test_catalog::test_discovery::TestMacroConfig;
///
/// // Create config with custom macros
/// let config = TestMacroConfig::new(vec![
///     "test".to_string(),
///     "tokio::test".to_string(),
///     "my_custom_test".to_string(),
/// ]);
///
/// // Or use defaults and add custom ones
/// let mut config = TestMacroConfig::default();
/// config.add_macro("my_framework::test");
/// ```
#[derive(Debug, Clone)]
pub struct TestMacroConfig {
    /// List of recognized test macro names.
    ///
    /// Macros are matched in order, so more specific patterns should come first.
    /// For example, "tokio::test" should come before "test" to avoid "test"
    /// matching the "test" part of "tokio::test".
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
        // Add to front to ensure more specific patterns match first
        self.macros.insert(0, macro_name.to_string());
    }

    /// Check if a macro name is recognized as a test macro.
    ///
    /// Returns the canonical name of the matching macro if found.
    pub fn find_matching_macro(&self, attr_str: &str) -> Option<&str> {
        for macro_name in &self.macros {
            // Check for the macro in the attribute string
            // Handle both "#[test]" and "#[tokio::test]" formats
            if attr_str.contains(macro_name.as_str()) {
                // Verify it's actually this macro and not a substring
                // e.g., "test" should not match "my_test_attr"
                if is_exact_macro_match(attr_str, macro_name) {
                    return Some(macro_name.as_str());
                }
            }
        }
        None
    }
}

/// Check if the attribute string is an exact match for the macro name.
///
/// This ensures "test" doesn't match "my_test_attr" or similar.
/// The attribute format is typically "#[macro_name]" or "#[macro_name(...)]".
fn is_exact_macro_match(attr_str: &str, macro_name: &str) -> bool {
    // Remove the "#[" prefix and trim whitespace
    let trimmed = attr_str
        .trim()
        .trim_start_matches("#[")
        .trim_start_matches('#')
        .trim_start_matches('[')
        .trim(); // Also trim leading whitespace after the bracket

    // Check if the macro name is at the start and followed by:
    // - End of string (after stripping ']')
    // - '(' for attributes with parameters
    // - ']' for simple attributes
    // - whitespace

    // The macro name should be at the start of the trimmed attribute
    if !trimmed.starts_with(macro_name) {
        return false;
    }

    // Check what follows the macro name
    let after_macro = &trimmed[macro_name.len()..];

    // Valid delimiters after the macro name
    after_macro.is_empty()
        || after_macro.starts_with(']')
        || after_macro.starts_with('(')
        || after_macro.starts_with(char::is_whitespace)
}

/// Source location information for a test function.
///
/// This is extracted from the rustdoc JSON `Span` field when available.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceLocation {
    /// Path to the source file containing the test.
    ///
    /// This path is relative to the workspace root as provided by rustdoc.
    pub file: PathBuf,

    /// Line number where the test function starts (1-indexed).
    pub line: u32,
}

/// Test-related attributes extracted from a function.
///
/// This struct captures all test-related attributes that may be present
/// on a test function, including the test macro itself and modifiers.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TestAttrs {
    /// Whether the function has a `#[test]` or equivalent test attribute.
    pub is_test: bool,

    /// Whether the function has the `#[ignore]` attribute.
    ///
    /// Ignored tests are compiled but not run by default.
    /// They can be run with `cargo test -- --ignored`.
    pub is_ignored: bool,

    /// Whether the function has the `#[should_panic]` attribute.
    ///
    /// Tests with this attribute are expected to panic; they pass if they do
    /// and fail if they don't.
    pub should_panic: bool,

    /// The macro that defined this test.
    ///
    /// Examples:
    /// - `"test"` for standard `#[test]` attribute
    /// - `"tokio::test"` for Tokio async tests
    /// - `"rstest"` for parameterized tests
    /// - Empty string if not a test function
    pub test_macro: String,
}

/// Extracted documentation from a test function.
///
/// This struct contains the parsed documentation comment from a test function,
/// split into a summary line and the full markdown content. This is useful for
/// generating test catalogs and reports that display test descriptions.
///
/// # Fields
///
/// - `summary`: The first non-empty, non-directive line of the doc comment
/// - `details_markdown`: The doc comment content as markdown (with directive lines removed)
/// - `raw`: The original unprocessed documentation string from rustdoc
/// - `directives`: Parsed directives extracted from the doc comment
///
/// # Example
///
/// For a doc comment like:
/// ```text
/// /// This is the summary line.
/// /// @tag smoke
/// /// @owner team-a
/// ///
/// /// This is additional detail about the test.
/// /// It can span multiple lines.
/// ```
///
/// The resulting `DocComment` would have:
/// - `summary`: `Some("This is the summary line.")`
/// - `details_markdown`: `Some("This is the summary line.\n\nThis is additional detail...")`
///   (note: directive lines are removed)
/// - `raw`: The original doc string including directives
/// - `directives`: Contains `tags: ["smoke"]`, `owner: Some("team-a")`
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DocComment {
    /// The first non-empty, non-directive line of the doc comment (the "summary").
    ///
    /// This is typically used as a brief description of the test in catalogs
    /// and reports. Returns `None` if the doc comment is empty or missing.
    /// Directive lines are skipped when determining the summary.
    pub summary: Option<String>,

    /// The doc comment content as markdown with directive lines removed.
    ///
    /// This includes the summary line and all subsequent content, preserving
    /// the original markdown formatting but excluding lines that contain
    /// directives. Returns `None` if the doc comment is empty or missing.
    pub details_markdown: Option<String>,

    /// The raw documentation string from rustdoc.
    ///
    /// This is the unprocessed string as provided by rustdoc, including any
    /// directive lines. Having access to the raw form can be useful for
    /// debugging or alternative processing.
    pub raw: Option<String>,

    /// Parsed directives extracted from the doc comment.
    ///
    /// Contains metadata such as tags, owner, ticket, and timeout that were
    /// specified using `@directive` syntax in the doc comment.
    pub directives: ParsedDirectives,
}

/// A discovered test function with its metadata.
///
/// This struct contains all the information needed to identify, filter,
/// and run a test function discovered from rustdoc JSON output.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TestFunction {
    /// The item ID in the rustdoc index.
    ///
    /// This can be used to look up additional information about the item
    /// in the crate's `index` or `paths` fields.
    pub id: Id,

    /// The function name (without module path).
    ///
    /// This is the name as it appears in the source code.
    pub name: String,

    /// Full module path to the test function.
    ///
    /// Format: `"crate_name::module::submodule::test_name"`
    ///
    /// This can be used with `cargo test` to run a specific test:
    /// ```sh
    /// cargo test crate_name::module::submodule::test_name
    /// ```
    pub path: String,

    /// Source file location if available.
    ///
    /// This is `None` if the test was generated by a macro expansion
    /// or if rustdoc didn't provide location information.
    pub source: Option<SourceLocation>,

    /// Test-related attributes.
    pub attrs: TestAttrs,

    /// Documentation comment extracted from the test function.
    ///
    /// Contains the parsed doc comment with summary and full markdown content.
    /// The `DocComment::default()` value is used if no documentation is present.
    pub docs: DocComment,
}

/// Check if an item is a test function.
///
/// This function determines whether a rustdoc `Item` represents a test function
/// by checking:
/// 1. The item is a function (not a struct, module, etc.)
/// 2. The item has a test-related attribute
///
/// # Arguments
///
/// * `item` - The rustdoc item to check.
///
/// # Returns
///
/// `true` if the item is a test function, `false` otherwise.
///
/// # Example
///
/// ```no_run
/// use cargo_test_catalog::parse::{parse_rustdoc_json, iter_all_items};
/// use cargo_test_catalog::test_discovery::is_test_function;
/// use std::path::Path;
///
/// let krate = parse_rustdoc_json(Path::new("target/doc/my_crate.json"))?;
///
/// for (id, item) in iter_all_items(&krate) {
///     if is_test_function(item) {
///         println!("Found test: {:?}", item.name);
///     }
/// }
/// # Ok::<(), anyhow::Error>(())
/// ```
pub fn is_test_function(item: &Item) -> bool {
    is_test_function_with_config(item, &TestMacroConfig::default())
}

/// Check if an item is a test function using a custom macro configuration.
///
/// This is the configurable version of [`is_test_function`] that allows
/// specifying which macros should be recognized as test macros.
///
/// # Arguments
///
/// * `item` - The rustdoc item to check.
/// * `config` - Configuration specifying which macros to recognize.
///
/// # Returns
///
/// `true` if the item is a test function, `false` otherwise.
pub fn is_test_function_with_config(item: &Item, config: &TestMacroConfig) -> bool {
    // First, check if it's a function
    if !matches!(&item.inner, ItemEnum::Function(_)) {
        return false;
    }

    // Check for test-related attributes
    for attr in &item.attrs {
        if let Attribute::Other(attr_str) = attr {
            if config.find_matching_macro(attr_str).is_some() {
                return true;
            }
        }
    }

    false
}

/// Extract test-related attributes from an item.
///
/// This function extracts all test-related attributes from an item,
/// including the test macro type and modifiers like `#[ignore]` and
/// `#[should_panic]`.
///
/// # Arguments
///
/// * `item` - The rustdoc item to extract attributes from.
///
/// # Returns
///
/// A [`TestAttrs`] struct containing the extracted attributes.
///
/// # Example
///
/// ```no_run
/// use cargo_test_catalog::parse::{parse_rustdoc_json, iter_all_items};
/// use cargo_test_catalog::test_discovery::extract_test_attrs;
/// use rustdoc_types::ItemEnum;
/// use std::path::Path;
///
/// let krate = parse_rustdoc_json(Path::new("target/doc/my_crate.json"))?;
///
/// for (id, item) in iter_all_items(&krate) {
///     if matches!(&item.inner, ItemEnum::Function(_)) {
///         let attrs = extract_test_attrs(item);
///         if attrs.is_test {
///             println!("Test: {:?} (macro: {})", item.name, attrs.test_macro);
///             if attrs.is_ignored {
///                 println!("  -> ignored");
///             }
///         }
///     }
/// }
/// # Ok::<(), anyhow::Error>(())
/// ```
pub fn extract_test_attrs(item: &Item) -> TestAttrs {
    extract_test_attrs_with_config(item, &TestMacroConfig::default())
}

/// Extract test-related attributes using a custom macro configuration.
///
/// This is the configurable version of [`extract_test_attrs`].
///
/// # Arguments
///
/// * `item` - The rustdoc item to extract attributes from.
/// * `config` - Configuration specifying which macros to recognize.
///
/// # Returns
///
/// A [`TestAttrs`] struct containing the extracted attributes.
pub fn extract_test_attrs_with_config(item: &Item, config: &TestMacroConfig) -> TestAttrs {
    let mut attrs = TestAttrs::default();

    for attr in &item.attrs {
        // Only process Other attributes, which contain test-related info
        // Known attribute variants (like Repr, MustUse, etc.) don't contain test attrs
        if let Attribute::Other(attr_str) = attr {
            // Check for test macro
            if let Some(macro_name) = config.find_matching_macro(attr_str) {
                attrs.is_test = true;
                attrs.test_macro = macro_name.to_string();
            }

            // Check for ignore attribute
            // Handle both "#[ignore]" and "#[ignore = "reason"]"
            if is_ignore_attribute(attr_str) {
                attrs.is_ignored = true;
            }

            // Check for should_panic attribute
            // Handle both "#[should_panic]" and "#[should_panic(expected = "...")]"
            if is_should_panic_attribute(attr_str) {
                attrs.should_panic = true;
            }
        }
    }

    attrs
}

/// Check if an attribute string represents the `#[ignore]` attribute.
///
/// Handles various formats:
/// - `#[ignore]`
/// - `#[ignore = "reason"]`
/// - `#[ ignore ]` (with whitespace)
fn is_ignore_attribute(attr_str: &str) -> bool {
    // Use the existing has_attribute-style check for "ignore"
    // We need to be careful not to match "ignored" or similar
    let trimmed = attr_str.trim();

    // Check if it's an ignore attribute
    if !trimmed.contains("ignore") {
        return false;
    }

    // Extract the attribute name part (after #[ and before ] or =)
    let content = trimmed
        .trim_start_matches("#[")
        .trim_start_matches('#')
        .trim_start_matches('[')
        .trim();

    // Check if "ignore" is the attribute name
    content.starts_with("ignore")
        && (content.len() == 6  // exactly "ignore"
            || content[6..].starts_with(']')  // ignore]
            || content[6..].starts_with(char::is_whitespace)  // ignore with space
            || content[6..].starts_with('=')  // ignore = "reason"
            || content[6..].starts_with('(')) // ignore(...)
}

/// Check if an attribute string represents the `#[should_panic]` attribute.
///
/// Handles various formats:
/// - `#[should_panic]`
/// - `#[should_panic(expected = "...")]`
/// - `#[ should_panic ]` (with whitespace)
fn is_should_panic_attribute(attr_str: &str) -> bool {
    let trimmed = attr_str.trim();

    if !trimmed.contains("should_panic") {
        return false;
    }

    let content = trimmed
        .trim_start_matches("#[")
        .trim_start_matches('#')
        .trim_start_matches('[')
        .trim();

    content.starts_with("should_panic")
        && (content.len() == 12  // exactly "should_panic"
            || content[12..].starts_with(']')
            || content[12..].starts_with(char::is_whitespace)
            || content[12..].starts_with('('))
}

// =============================================================================
// Documentation Extraction Functions
// =============================================================================

/// Extract documentation from a rustdoc Item.
///
/// This function extracts the documentation comment from an item and parses it
/// into a `DocComment` structure with a summary line, markdown content, and
/// parsed directives. Directive lines (e.g., `@tag smoke`) are extracted and
/// removed from the `details_markdown` field.
///
/// # Arguments
///
/// * `item` - The rustdoc item to extract documentation from.
///
/// # Returns
///
/// A `DocComment` struct containing:
/// - `summary`: The first non-empty, non-directive line of the doc comment
/// - `details_markdown`: The doc comment as markdown with directive lines removed
/// - `raw`: The raw documentation string (including directives)
/// - `directives`: Parsed directives (tags, owner, ticket, timeout)
///
/// All text fields will be `None` if the item has no documentation or only whitespace.
///
/// # Example
///
/// ```no_run
/// use cargo_test_catalog::parse::{parse_rustdoc_json, iter_all_items};
/// use cargo_test_catalog::test_discovery::extract_docs;
/// use std::path::Path;
///
/// let krate = parse_rustdoc_json(Path::new("target/doc/my_crate.json"))?;
///
/// for (_, item) in iter_all_items(&krate) {
///     let docs = extract_docs(item);
///     if let Some(summary) = &docs.summary {
///         println!("Summary: {}", summary);
///     }
///     for tag in &docs.directives.tags {
///         println!("  Tag: {}", tag);
///     }
/// }
/// # Ok::<(), anyhow::Error>(())
/// ```
pub fn extract_docs(item: &Item) -> DocComment {
    // The docs field in rustdoc Item is Option<String>
    match &item.docs {
        Some(docs_str) => {
            // Check if the docs are effectively empty (only whitespace)
            let trimmed = docs_str.trim();
            if trimmed.is_empty() {
                return DocComment::default();
            }

            // Parse directives from the doc comment
            let parse_result = parse_directives(docs_str);

            // Parse the summary (first non-empty, non-directive line)
            // Use the cleaned docs for summary extraction
            let summary =
                parse_result.cleaned_docs.as_ref().and_then(|cleaned| parse_summary(cleaned));

            // details_markdown is the cleaned docs (with directives removed)
            let details_markdown = parse_result.cleaned_docs;

            // Raw is the original string as-is (including directives)
            let raw = Some(docs_str.clone());

            DocComment {
                summary,
                details_markdown,
                raw,
                directives: parse_result.directives,
            }
        }
        None => DocComment::default(),
    }
}

/// Extract the first non-empty line as a summary.
///
/// This function parses the documentation string and returns the first line
/// that contains meaningful content. Blank lines and lines containing only
/// whitespace are skipped.
///
/// # Arguments
///
/// * `docs` - The documentation string to parse.
///
/// # Returns
///
/// The first non-empty line with leading and trailing whitespace trimmed,
/// or `None` if the documentation is empty or contains only whitespace lines.
///
/// # Example
///
/// ```
/// use cargo_test_catalog::test_discovery::parse_summary;
///
/// // Simple case
/// assert_eq!(parse_summary("This is a summary."), Some("This is a summary.".to_string()));
///
/// // Multi-line case - returns first non-empty line
/// let docs = "This is the summary.\n\nMore details here.";
/// assert_eq!(parse_summary(docs), Some("This is the summary.".to_string()));
///
/// // Empty case
/// assert_eq!(parse_summary(""), None);
/// assert_eq!(parse_summary("   \n   "), None);
/// ```
pub fn parse_summary(docs: &str) -> Option<String> {
    // Iterate through lines and find the first non-empty one
    for line in docs.lines() {
        let trimmed = line.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_string());
        }
    }
    None
}

/// Strip common markdown formatting from a line for cleaner display.
///
/// This is an optional helper function that removes common markdown inline
/// formatting like bold (`**text**`), italic (`*text*` or `_text_`), and
/// inline code (`` `code` ``). This can be useful when displaying summaries
/// in contexts where markdown rendering is not available.
///
/// # Arguments
///
/// * `line` - The line to strip markdown formatting from.
///
/// # Returns
///
/// The line with basic markdown formatting removed.
///
/// # Note
///
/// This function performs basic stripping and may not handle all markdown
/// edge cases. For full markdown processing, consider using a proper
/// markdown parsing library.
///
/// # Example
///
/// ```
/// use cargo_test_catalog::test_discovery::strip_markdown_formatting;
///
/// assert_eq!(strip_markdown_formatting("**bold** text"), "bold text");
/// assert_eq!(strip_markdown_formatting("`code` example"), "code example");
/// assert_eq!(strip_markdown_formatting("*italic* word"), "italic word");
/// ```
pub fn strip_markdown_formatting(line: &str) -> String {
    let mut result = line.to_string();

    // Remove inline code (backticks) - handle single backticks
    // We need to be careful not to mangle code blocks
    result = strip_inline_markers(&result, '`');

    // Remove bold (**text**)
    result = strip_double_markers(&result, '*');

    // Remove bold with underscores (__text__)
    result = strip_double_markers(&result, '_');

    // Remove italic (*text* or _text_) - single markers
    // Do this after double markers to avoid issues
    result = strip_single_markers(&result, '*');
    result = strip_single_markers(&result, '_');

    result
}

/// Helper to strip paired inline markers like backticks for code.
fn strip_inline_markers(text: &str, marker: char) -> String {
    let mut result = String::with_capacity(text.len());
    let mut inside_marker = false;

    for c in text.chars() {
        if c == marker {
            // Toggle state - we're either entering or leaving marked section
            inside_marker = !inside_marker;
            // Don't add the marker to result
        } else {
            result.push(c);
        }
    }

    result
}

/// Helper to strip double character markers like ** for bold.
fn strip_double_markers(text: &str, marker: char) -> String {
    let double = format!("{}{}", marker, marker);
    text.replace(&double, "")
}

/// Helper to strip single character markers like * for italic.
///
/// Uses a simple toggle approach: when we see a marker, we toggle
/// "inside emphasis" state and skip the marker character. This works
/// for properly paired markers. Unpaired markers are preserved.
fn strip_single_markers(text: &str, marker: char) -> String {
    // Count markers - if odd number, don't strip (malformed)
    let marker_count = text.chars().filter(|&c| c == marker).count();
    if marker_count % 2 != 0 {
        return text.to_string();
    }

    // Use the same toggle approach as backticks
    let mut result = String::with_capacity(text.len());
    let mut inside_marker = false;

    for c in text.chars() {
        if c == marker {
            // Toggle state and skip the marker
            inside_marker = !inside_marker;
        } else {
            result.push(c);
        }
    }

    result
}

/// Build the full module path for an item in a crate.
///
/// This function constructs the fully qualified path for an item by looking
/// up its path in the crate's `paths` field.
///
/// # Arguments
///
/// * `krate` - The parsed crate containing path information.
/// * `item_id` - The ID of the item to build the path for.
///
/// # Returns
///
/// The fully qualified path as a `::` separated string (e.g., "my_crate::module::item").
/// Returns an empty string if the path cannot be determined.
///
/// # Example
///
/// ```no_run
/// use cargo_test_catalog::parse::parse_rustdoc_json;
/// use cargo_test_catalog::test_discovery::build_module_path;
/// use rustdoc_types::Id;
/// use std::path::Path;
///
/// let krate = parse_rustdoc_json(Path::new("target/doc/my_crate.json"))?;
///
/// // Look up path for item with ID 42
/// let path = build_module_path(&krate, &Id(42));
/// println!("Full path: {}", path);
/// # Ok::<(), anyhow::Error>(())
/// ```
pub fn build_module_path(krate: &Crate, item_id: &Id) -> String {
    // First, try to look up in the paths map
    if let Some(item_summary) = krate.paths.get(item_id) {
        return item_summary.path.join("::");
    }

    // Fallback: If the item is in the index but not in paths,
    // try to construct the path from the item name
    // This can happen for some internal items
    if let Some(item) = krate.index.get(item_id) {
        if let Some(name) = &item.name {
            // If we can find the crate name from the root module, use it
            if let Some(root_item) = krate.index.get(&krate.root) {
                if let Some(crate_name) = &root_item.name {
                    return format!("{}::{}", crate_name, name);
                }
            }
            return name.clone();
        }
    }

    String::new()
}

/// Find all test functions in a crate.
///
/// This is the main entry point for test discovery. It scans all items in the
/// crate's index and returns information about each test function found.
///
/// # Arguments
///
/// * `krate` - The parsed crate to search for tests.
///
/// # Returns
///
/// A vector of [`TestFunction`] structs, one for each test found.
/// The vector is empty if no tests are found.
///
/// # Example
///
/// ```no_run
/// use cargo_test_catalog::parse::parse_rustdoc_json;
/// use cargo_test_catalog::test_discovery::find_all_tests;
/// use std::path::Path;
///
/// let krate = parse_rustdoc_json(Path::new("target/doc/my_crate.json"))?;
/// let tests = find_all_tests(&krate);
///
/// println!("Found {} tests:", tests.len());
/// for test in &tests {
///     print!("  {} ", test.path);
///     if test.attrs.is_ignored {
///         print!("[ignored] ");
///     }
///     if test.attrs.should_panic {
///         print!("[should_panic] ");
///     }
///     println!("({})", test.attrs.test_macro);
/// }
/// # Ok::<(), anyhow::Error>(())
/// ```
pub fn find_all_tests(krate: &Crate) -> Vec<TestFunction> {
    find_all_tests_with_config(krate, &TestMacroConfig::default())
}

/// Find all test functions using a custom macro configuration.
///
/// This is the configurable version of [`find_all_tests`].
///
/// # Arguments
///
/// * `krate` - The parsed crate to search for tests.
/// * `config` - Configuration specifying which macros to recognize.
///
/// # Returns
///
/// A vector of [`TestFunction`] structs, one for each test found.
pub fn find_all_tests_with_config(krate: &Crate, config: &TestMacroConfig) -> Vec<TestFunction> {
    let mut tests = Vec::new();

    for (id, item) in &krate.index {
        // Skip non-function items early
        if !matches!(&item.inner, ItemEnum::Function(_)) {
            continue;
        }

        // Check if it's a test function
        if !is_test_function_with_config(item, config) {
            continue;
        }

        // Extract test attributes
        let attrs = extract_test_attrs_with_config(item, config);

        // Get the function name
        let name = item.name.clone().unwrap_or_default();

        // Build the full path
        let path = build_module_path(krate, id);

        // Extract source location if available
        let source = item.span.as_ref().map(|span| SourceLocation {
            file: span.filename.clone(),
            line: span.begin.0 as u32,
        });

        // Extract documentation comment
        let docs = extract_docs(item);

        tests.push(TestFunction {
            id: *id,
            name,
            path,
            source,
            attrs,
            docs,
        });
    }

    // Sort tests by path for consistent, deterministic output
    tests.sort_by(|a, b| a.path.cmp(&b.path));

    tests
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Verifies simple test macro patterns match correctly.
    #[test]
    fn test_is_exact_macro_match_simple_test() {
        assert!(is_exact_macro_match("#[test]", "test"));
        assert!(is_exact_macro_match("#[ test ]", "test"));
        assert!(is_exact_macro_match("#[test()]", "test"));
    }

    /// Verifies namespaced macros like tokio::test match correctly.
    #[test]
    fn test_is_exact_macro_match_namespaced() {
        assert!(is_exact_macro_match("#[tokio::test]", "tokio::test"));
        assert!(is_exact_macro_match(
            "#[async_std::test]",
            "async_std::test"
        ));
        assert!(is_exact_macro_match("#[rstest]", "rstest"));
    }

    /// Verifies macros with parameters still match correctly.
    #[test]
    fn test_is_exact_macro_match_with_params() {
        assert!(is_exact_macro_match(
            "#[tokio::test(flavor = \"multi_thread\")]",
            "tokio::test"
        ));
        assert!(is_exact_macro_match("#[rstest(a, b)]", "rstest"));
    }

    /// Verifies partial macro names are rejected.
    #[test]
    fn test_is_exact_macro_match_rejects_partial() {
        // "test" should not match inside "my_test"
        assert!(!is_exact_macro_match("#[my_test]", "test"));
        assert!(!is_exact_macro_match("#[test_helper]", "test"));
    }

    /// Verifies ignore attribute detection with various formats.
    #[test]
    fn test_is_ignore_attribute() {
        assert!(is_ignore_attribute("#[ignore]"));
        assert!(is_ignore_attribute("#[ ignore ]"));
        assert!(is_ignore_attribute("#[ignore = \"reason\"]"));
        assert!(is_ignore_attribute("#[ignore(\"reason\")]"));

        // Should not match
        assert!(!is_ignore_attribute("#[ignored]"));
        assert!(!is_ignore_attribute("#[some_ignore_thing]"));
    }

    /// Verifies should_panic attribute detection with various formats.
    #[test]
    fn test_is_should_panic_attribute() {
        assert!(is_should_panic_attribute("#[should_panic]"));
        assert!(is_should_panic_attribute("#[ should_panic ]"));
        assert!(is_should_panic_attribute(
            "#[should_panic(expected = \"error\")]"
        ));

        // Should not match
        assert!(!is_should_panic_attribute("#[should_panics]"));
        assert!(!is_should_panic_attribute("#[my_should_panic]"));
    }

    /// Verifies default TestMacroConfig includes standard test macros.
    #[test]
    fn test_macro_config_default() {
        let config = TestMacroConfig::default();
        assert!(config.macros.contains(&"test".to_string()));
        assert!(config.macros.contains(&"tokio::test".to_string()));
        assert!(config.macros.contains(&"rstest".to_string()));
    }

    /// Verifies find_matching_macro returns correct matches.
    #[test]
    fn test_macro_config_find_matching() {
        let config = TestMacroConfig::default();

        assert_eq!(config.find_matching_macro("#[test]"), Some("test"));
        assert_eq!(
            config.find_matching_macro("#[tokio::test]"),
            Some("tokio::test")
        );
        assert_eq!(config.find_matching_macro("#[rstest]"), Some("rstest"));
        assert_eq!(config.find_matching_macro("#[not_a_test]"), None);
    }

    /// Verifies custom macros can be added and matched.
    #[test]
    fn test_macro_config_add_custom() {
        let mut config = TestMacroConfig::default();
        config.add_macro("my_framework::test");

        // Custom macro should be found
        assert_eq!(
            config.find_matching_macro("#[my_framework::test]"),
            Some("my_framework::test")
        );

        // Existing macros still work
        assert_eq!(config.find_matching_macro("#[test]"), Some("test"));
    }

    /// Verifies TestAttrs default has all flags false and empty macro.
    #[test]
    fn test_test_attrs_default() {
        let attrs = TestAttrs::default();
        assert!(!attrs.is_test);
        assert!(!attrs.is_ignored);
        assert!(!attrs.should_panic);
        assert!(attrs.test_macro.is_empty());
    }

    // =========================================================================
    // DocComment and doc extraction tests
    // =========================================================================

    /// Verifies DocComment default has all fields as None.
    #[test]
    fn test_doc_comment_default() {
        let doc = DocComment::default();
        assert!(doc.summary.is_none());
        assert!(doc.details_markdown.is_none());
        assert!(doc.raw.is_none());
    }

    /// Verifies single-line doc is parsed as summary.
    #[test]
    fn test_parse_summary_single_line() {
        let result = parse_summary("This is a simple test.");
        assert_eq!(result, Some("This is a simple test.".to_string()));
    }

    /// Verifies first paragraph is extracted as summary from multiline docs.
    #[test]
    fn test_parse_summary_multiline() {
        let docs = "This is the summary line.\n\nThis is additional detail.";
        let result = parse_summary(docs);
        assert_eq!(result, Some("This is the summary line.".to_string()));
    }

    /// Verifies empty or whitespace-only input returns None.
    #[test]
    fn test_parse_summary_empty() {
        assert_eq!(parse_summary(""), None);
        assert_eq!(parse_summary("   "), None);
        assert_eq!(parse_summary("\n\n"), None);
        assert_eq!(parse_summary("   \n   \n   "), None);
    }

    /// Verifies leading blank lines are skipped when parsing summary.
    #[test]
    fn test_parse_summary_leading_blank_lines() {
        let docs = "\n\n  This should be the summary.";
        let result = parse_summary(docs);
        assert_eq!(result, Some("This should be the summary.".to_string()));
    }

    /// Verifies whitespace is trimmed from summary.
    #[test]
    fn test_parse_summary_trims_whitespace() {
        let docs = "   Whitespace around summary   ";
        let result = parse_summary(docs);
        assert_eq!(result, Some("Whitespace around summary".to_string()));
    }

    /// Verifies backtick code formatting is stripped.
    #[test]
    fn test_strip_markdown_formatting_backticks() {
        assert_eq!(strip_markdown_formatting("`code` example"), "code example");
        assert_eq!(
            strip_markdown_formatting("Use `foo()` and `bar()`"),
            "Use foo() and bar()"
        );
    }

    /// Verifies bold markdown formatting is stripped.
    #[test]
    fn test_strip_markdown_formatting_bold() {
        assert_eq!(strip_markdown_formatting("**bold** text"), "bold text");
        assert_eq!(strip_markdown_formatting("__also bold__"), "also bold");
    }

    /// Verifies italic markdown formatting is stripped.
    #[test]
    fn test_strip_markdown_formatting_italic() {
        assert_eq!(strip_markdown_formatting("*italic* word"), "italic word");
        assert_eq!(strip_markdown_formatting("_also italic_"), "also italic");
    }

    /// Verifies mixed markdown formatting is stripped correctly.
    #[test]
    fn test_strip_markdown_formatting_mixed() {
        let input = "**Bold** and `code` and *italic*";
        let result = strip_markdown_formatting(input);
        assert_eq!(result, "Bold and code and italic");
    }

    /// Verifies plain text passes through unchanged.
    #[test]
    fn test_strip_markdown_formatting_no_formatting() {
        let input = "Plain text without formatting";
        assert_eq!(strip_markdown_formatting(input), input);
    }
}
