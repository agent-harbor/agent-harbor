// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Golden test crate for cargo-test-catalog integration tests.
//!
//! This crate contains test functions with various documentation styles and
//! metadata directives to verify:
//!
//! - Catalog entry generation with stable IDs
//! - Doc comment parsing and directive extraction
//! - Lint rule detection (R001-R004)
//!
//! # Test Functions
//!
//! The tests in this crate demonstrate:
//!
//! 1. **Full documentation** - Complete docs with summary, details, and all directives
//! 2. **Minimal documentation** - Just a summary line
//! 3. **Multiple tags** - Test with several classification tags
//! 4. **No documentation** - Triggers R001 lint violation
//! 5. **Details without summary** - Triggers R002 lint violation
//! 6. **Invalid tag** - Triggers R003 lint violation
//! 7. **Duplicate tags** - Triggers R004 lint violation
//!
//! The test functions are intentionally named to sort deterministically
//! for consistent golden file output.

/// A placeholder function to make this a valid library.
pub fn placeholder() {}

#[cfg(test)]
mod tests {
    //! Test module containing test functions for golden file generation.

    // =========================================================================
    // Test 1: Full Documentation
    // =========================================================================

    /// Test with complete documentation demonstrating all features.
    ///
    /// This test verifies that the user authentication flow works correctly
    /// when valid credentials are provided. It exercises the full login path
    /// including session token generation.
    ///
    /// @tag auth
    /// @tag smoke
    /// @owner security-team
    /// @ticket JIRA-1234
    /// @timeout 30s
    #[test]
    fn test_01_full_documentation() {
        // This test intentionally does nothing - it exists for catalog testing
        assert!(true);
    }

    // =========================================================================
    // Test 2: Minimal Documentation
    // =========================================================================

    /// Test with minimal documentation - just a summary line.
    #[test]
    fn test_02_minimal_documentation() {
        assert!(true);
    }

    // =========================================================================
    // Test 3: Multiple Tags
    // =========================================================================

    /// Test demonstrating multiple classification tags.
    ///
    /// This test is tagged with several categories to show that multiple
    /// tags are correctly extracted and included in the catalog.
    ///
    /// @tag integration
    /// @tag database
    /// @tag slow
    /// @tag regression
    #[test]
    fn test_03_multiple_tags() {
        assert!(true);
    }

    // =========================================================================
    // Test 4: No Documentation (R001 Violation)
    // =========================================================================

    #[test]
    fn test_04_no_documentation() {
        // This test has no documentation and should trigger R001
        assert!(true);
    }

    // =========================================================================
    // Test 5: Details Without Summary (R002 Violation)
    // =========================================================================

    ///
    /// This test has documentation details but the first line is blank,
    /// which means there is no summary. This should trigger R002.
    ///
    /// @tag validation
    #[test]
    fn test_05_no_summary() {
        assert!(true);
    }

    // =========================================================================
    // Test 6: Invalid Tag (R003 Violation)
    // =========================================================================

    /// Test with an invalid tag slug format.
    ///
    /// The tag below uses uppercase letters which violates the slug format
    /// rules. This should trigger R003.
    ///
    /// @tag InvalidTag
    /// @tag valid-tag
    #[test]
    fn test_06_invalid_tag() {
        assert!(true);
    }

    // =========================================================================
    // Test 7: Duplicate Tags (R004 Violation)
    // =========================================================================

    /// Test with duplicate tags.
    ///
    /// The same tag appears multiple times which is wasteful and may indicate
    /// copy-paste errors. This should trigger R004.
    ///
    /// @tag smoke
    /// @tag regression
    /// @tag smoke
    #[test]
    fn test_07_duplicate_tags() {
        assert!(true);
    }

    // =========================================================================
    // Test 8: Test Attributes
    // =========================================================================

    /// Test with ignore attribute.
    ///
    /// This test has the #[ignore] attribute and should have `ignore: true`
    /// in the catalog entry.
    ///
    /// @tag slow
    /// @owner platform-team
    #[test]
    #[ignore]
    fn test_08_ignored() {
        assert!(true);
    }

    /// Test with should_panic attribute.
    ///
    /// This test expects a panic to occur. The catalog should capture
    /// the `should_panic: true` attribute.
    ///
    /// @tag error-handling
    #[test]
    #[should_panic]
    fn test_09_should_panic() {
        panic!("This panic is expected");
    }
}
