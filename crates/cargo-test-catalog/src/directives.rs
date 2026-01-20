// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Directive parsing for test documentation comments.
//!
//! This module provides functionality to parse special directives from doc comments
//! that provide metadata for test functions. Directives follow the format `@directive value`
//! or `@directive <value>`.
//!
//! # Supported Directives
//!
//! - `@tag <slug>` - Tags for classification (can appear multiple times)
//! - `@owner <value>` - Owner of the test (team or individual)
//! - `@ticket <value>` - Associated ticket/issue ID
//! - `@timeout <value>` - Timeout duration (e.g., "30s", "5m")
//!
//! # Example
//!
//! ```rust
//! use cargo_test_catalog::directives::parse_directives;
//!
//! let docs = "Test that validates user authentication.\n\
//!             @tag auth\n\
//!             @tag smoke\n\
//!             @owner security-team\n\
//!             @timeout 10s\n\
//!             \n\
//!             This test verifies the authentication flow works correctly.";
//!
//! let result = parse_directives(docs);
//!
//! assert_eq!(result.directives.tags, vec!["auth", "smoke"]);
//! assert_eq!(result.directives.owner, Some("security-team".to_string()));
//! assert_eq!(result.directives.timeout, Some("10s".to_string()));
//! assert!(result.directives.ticket.is_none());
//! assert!(result.errors.is_empty());
//!
//! // Cleaned docs have directive lines removed
//! let cleaned = result.cleaned_docs.unwrap();
//! assert!(cleaned.contains("Test that validates user authentication."));
//! assert!(cleaned.contains("This test verifies the authentication flow works correctly."));
//! assert!(!cleaned.contains("@tag"));
//! ```
//!
//! # Slug Validation
//!
//! Tag slugs must follow these rules:
//! - Start with a lowercase letter or digit
//! - Contain only lowercase letters, digits, underscores, or hyphens
//! - Maximum 32 characters
//!
//! Invalid slugs are reported as errors but do not prevent parsing from completing.
//!
//! # References
//!
//! - Directive format inspired by JSDoc and similar documentation systems
//! - Slug validation pattern: `^[a-z0-9][a-z0-9_-]{0,31}$`

use std::fmt;

/// Parsed directives from a doc comment.
///
/// This struct contains all the metadata extracted from directive lines in a
/// documentation comment. Each field corresponds to a specific directive type.
///
/// # Example
///
/// ```
/// use cargo_test_catalog::directives::ParsedDirectives;
///
/// let directives = ParsedDirectives {
///     tags: vec!["smoke".to_string(), "regression".to_string()],
///     owner: Some("platform-team".to_string()),
///     ticket: Some("JIRA-1234".to_string()),
///     timeout: Some("30s".to_string()),
/// };
///
/// assert_eq!(directives.tags.len(), 2);
/// ```
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ParsedDirectives {
    /// Tags for classification (e.g., "smoke", "regression", "slow").
    ///
    /// Tags are collected in the order they appear in the doc comment.
    /// Multiple `@tag` directives can be used to assign multiple tags.
    pub tags: Vec<String>,

    /// Owner of the test (team or individual).
    ///
    /// Only one owner is allowed. If multiple `@owner` directives are present,
    /// the last one wins (later occurrences overwrite earlier ones).
    pub owner: Option<String>,

    /// Associated ticket/issue ID.
    ///
    /// This can be a JIRA ticket, GitHub issue number, or any other reference.
    /// If multiple `@ticket` directives are present, the last one wins.
    pub ticket: Option<String>,

    /// Timeout duration (e.g., "30s", "5m").
    ///
    /// The value is stored as a string and not parsed or validated.
    /// If multiple `@timeout` directives are present, the last one wins.
    pub timeout: Option<String>,
}

/// Result of parsing directives from a doc comment.
///
/// This struct contains:
/// - The parsed directives themselves
/// - The cleaned documentation with directive lines removed
/// - Any validation errors encountered during parsing
///
/// # Example
///
/// ```
/// use cargo_test_catalog::directives::parse_directives;
///
/// let result = parse_directives("Summary line.\n@tag smoke\n\nDetails here.");
///
/// // Access the parsed directives
/// assert_eq!(result.directives.tags, vec!["smoke"]);
///
/// // Access the cleaned documentation
/// let cleaned = result.cleaned_docs.unwrap();
/// assert!(cleaned.contains("Summary line."));
/// assert!(cleaned.contains("Details here."));
/// assert!(!cleaned.contains("@tag"));
///
/// // Check for errors
/// assert!(result.errors.is_empty());
/// ```
#[derive(Debug, Clone)]
pub struct DirectiveParseResult {
    /// The parsed directives extracted from the doc comment.
    pub directives: ParsedDirectives,

    /// The doc comment content with directive lines removed.
    ///
    /// This is `None` if the resulting content is empty after removing
    /// all directive lines and trimming whitespace.
    pub cleaned_docs: Option<String>,

    /// Any validation errors found during parsing.
    ///
    /// Errors do not prevent parsing from completing; invalid directives
    /// are reported here but the parsing continues.
    pub errors: Vec<DirectiveError>,
}

/// Errors that can occur when parsing directives.
///
/// These errors are collected during parsing and reported in the
/// [`DirectiveParseResult::errors`] field. They do not prevent parsing
/// from completing.
///
/// # Example
///
/// ```
/// use cargo_test_catalog::directives::parse_directives;
///
/// // Invalid tag with uppercase letters
/// let result = parse_directives("@tag InvalidTag");
///
/// assert_eq!(result.errors.len(), 1);
/// assert_eq!(result.errors[0].directive, "tag");
/// assert!(result.errors[0].message.contains("must start with"));
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirectiveError {
    /// The line number (1-indexed) where the error occurred.
    pub line_number: usize,

    /// The directive name that caused the error.
    pub directive: String,

    /// A human-readable description of the error.
    pub message: String,
}

impl fmt::Display for DirectiveError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "line {}: @{}: {}",
            self.line_number, self.directive, self.message
        )
    }
}

/// Known directive names that we recognize.
///
/// Unknown directives are silently ignored (they could be flagged for linting
/// in a future enhancement).
const KNOWN_DIRECTIVES: &[&str] = &["tag", "owner", "ticket", "timeout"];

/// Maximum length for a tag slug.
const MAX_SLUG_LENGTH: usize = 32;

/// Parse directives from a doc comment string.
///
/// This function extracts directive metadata from a documentation comment and
/// returns the parsed directives, the cleaned documentation (with directive
/// lines removed), and any validation errors encountered.
///
/// # Arguments
///
/// * `docs` - The documentation comment string to parse.
///
/// # Returns
///
/// A [`DirectiveParseResult`] containing:
/// - `directives`: The extracted metadata
/// - `cleaned_docs`: The doc comment with directive lines removed
/// - `errors`: Any validation errors encountered
///
/// # Directive Format
///
/// Directives follow the format `@directive value` where:
/// - The line must contain `@` followed by the directive name
/// - The value follows the directive name, separated by whitespace
/// - Values can optionally be wrapped in angle brackets: `@directive <value>`
///
/// # Example
///
/// ```
/// use cargo_test_catalog::directives::parse_directives;
///
/// let docs = "Test description.\n@tag smoke\n@owner team-a\n\nMore details.";
/// let result = parse_directives(docs);
///
/// assert_eq!(result.directives.tags, vec!["smoke"]);
/// assert_eq!(result.directives.owner, Some("team-a".to_string()));
/// ```
pub fn parse_directives(docs: &str) -> DirectiveParseResult {
    let mut directives = ParsedDirectives::default();
    let mut errors = Vec::new();
    let mut cleaned_lines = Vec::new();

    for (line_idx, line) in docs.lines().enumerate() {
        let line_number = line_idx + 1; // 1-indexed for error reporting

        if is_directive_line(line) {
            // Parse the directive
            if let Some((name, value)) = parse_directive_line(line) {
                match name.as_str() {
                    "tag" => {
                        // Validate the tag slug
                        if let Err(error_msg) = validate_tag_slug(&value) {
                            errors.push(DirectiveError {
                                line_number,
                                directive: "tag".to_string(),
                                message: error_msg,
                            });
                        }
                        // Add the tag even if validation failed (for flexibility)
                        directives.tags.push(value);
                    }
                    "owner" => {
                        // Later occurrences overwrite earlier ones
                        directives.owner = Some(value);
                    }
                    "ticket" => {
                        // Later occurrences overwrite earlier ones
                        directives.ticket = Some(value);
                    }
                    "timeout" => {
                        // Later occurrences overwrite earlier ones
                        directives.timeout = Some(value);
                    }
                    _ => {
                        // Unknown directive - silently ignore for now
                        // Could be flagged for linting in the future
                    }
                }
            }
            // Directive line is not added to cleaned_lines
        } else {
            // Non-directive line - keep it in the cleaned docs
            cleaned_lines.push(line);
        }
    }

    // Build the cleaned docs string
    // We need to handle the case where there might be trailing empty lines
    // from where directives were removed
    let cleaned_docs = build_cleaned_docs(&cleaned_lines);

    DirectiveParseResult {
        directives,
        cleaned_docs,
        errors,
    }
}

/// Build the cleaned documentation string from the remaining lines.
///
/// This function joins the lines and trims excessive whitespace while
/// preserving meaningful paragraph breaks.
fn build_cleaned_docs(lines: &[&str]) -> Option<String> {
    // Join all lines
    let joined = lines.join("\n");

    // Trim leading and trailing whitespace
    let trimmed = joined.trim();

    if trimmed.is_empty() {
        None
    } else {
        // Normalize multiple consecutive blank lines to at most two newlines
        // (one blank line between paragraphs)
        let normalized = normalize_blank_lines(trimmed);
        Some(normalized)
    }
}

/// Normalize consecutive blank lines to at most one blank line.
///
/// This prevents excessive whitespace in the cleaned docs when directive
/// lines were interspersed with blank lines.
fn normalize_blank_lines(text: &str) -> String {
    let mut result = String::with_capacity(text.len());
    let mut prev_was_blank = false;

    for line in text.lines() {
        let is_blank = line.trim().is_empty();

        if is_blank {
            if !prev_was_blank {
                // Add one blank line
                result.push('\n');
            }
            // Skip additional consecutive blank lines
            prev_was_blank = true;
        } else {
            if !result.is_empty() && !prev_was_blank {
                result.push('\n');
            }
            result.push_str(line);
            prev_was_blank = false;
        }
    }

    result
}

/// Check if a line is a directive line.
///
/// A line is considered a directive line if it contains `@` followed by
/// a known directive name. The `@` can be preceded by whitespace.
///
/// # Arguments
///
/// * `line` - The line to check.
///
/// # Returns
///
/// `true` if the line is a directive line, `false` otherwise.
///
/// # Example
///
/// ```
/// use cargo_test_catalog::directives::is_directive_line;
///
/// assert!(is_directive_line("@tag smoke"));
/// assert!(is_directive_line("  @tag smoke"));  // Leading whitespace OK
/// assert!(is_directive_line("@owner team-a"));
/// assert!(!is_directive_line("This is not a directive"));
/// assert!(!is_directive_line("email@example.com"));  // Not at start
/// assert!(!is_directive_line("@unknown_directive foo"));  // Unknown directive
/// ```
pub fn is_directive_line(line: &str) -> bool {
    let trimmed = line.trim();

    // Must start with @
    if !trimmed.starts_with('@') {
        return false;
    }

    // Check if it's a known directive
    // The directive name follows @ and ends at whitespace or end of string
    let after_at = &trimmed[1..];
    for known in KNOWN_DIRECTIVES {
        if let Some(after_directive) = after_at.strip_prefix(known) {
            // Make sure it's not just a prefix (e.g., @tagline vs @tag)
            if after_directive.is_empty()
                || after_directive.starts_with(char::is_whitespace)
                || after_directive.starts_with('<')
            {
                return true;
            }
        }
    }

    false
}

/// Parse a directive line into (name, value) pair.
///
/// This function extracts the directive name and value from a line that
/// is known to be a directive line (as determined by [`is_directive_line`]).
///
/// # Arguments
///
/// * `line` - The directive line to parse.
///
/// # Returns
///
/// `Some((name, value))` if the line is a valid directive with a value,
/// `None` if the line is not a valid directive or has no value.
///
/// # Value Formats
///
/// Values can be in these formats:
/// - Plain value: `@directive value`
/// - Bracketed value: `@directive <value>`
///
/// # Example
///
/// ```
/// use cargo_test_catalog::directives::parse_directive_line;
///
/// assert_eq!(
///     parse_directive_line("@tag smoke"),
///     Some(("tag".to_string(), "smoke".to_string()))
/// );
///
/// assert_eq!(
///     parse_directive_line("@owner <platform-team>"),
///     Some(("owner".to_string(), "platform-team".to_string()))
/// );
///
/// // Directive without value returns None
/// assert_eq!(parse_directive_line("@tag"), None);
/// ```
pub fn parse_directive_line(line: &str) -> Option<(String, String)> {
    let trimmed = line.trim();

    // Must start with @
    if !trimmed.starts_with('@') {
        return None;
    }

    let after_at = &trimmed[1..];

    // Find the directive name and value
    for known in KNOWN_DIRECTIVES {
        if let Some(after_directive) = after_at.strip_prefix(known) {
            // Check if there's a value (whitespace or < after directive name)
            let value_part = if after_directive.is_empty() {
                // No value provided
                return None;
            } else if after_directive.starts_with(char::is_whitespace) {
                // Value after whitespace
                after_directive.trim_start()
            } else if after_directive.starts_with('<') {
                // Value in angle brackets
                after_directive.trim_start_matches('<')
            } else {
                // Not a match (e.g., @tagline)
                continue;
            };

            if value_part.is_empty() {
                return None;
            }

            // Handle bracketed values: @directive <value>
            let value = if value_part.starts_with('<') {
                // Already stripped the first <, now handle the rest
                value_part.trim_start_matches('<').trim_end_matches('>').trim()
            } else if value_part.ends_with('>') && trimmed.contains('<') {
                // Value was in brackets but we partially stripped them
                value_part.trim_end_matches('>').trim()
            } else {
                value_part.trim()
            };

            if value.is_empty() {
                return None;
            }

            return Some((known.to_string(), value.to_string()));
        }
    }

    None
}

/// Validate a tag slug according to the slug format rules.
///
/// A valid slug must:
/// - Start with a lowercase letter (a-z) or digit (0-9)
/// - Contain only lowercase letters, digits, underscores, or hyphens
/// - Be at most 32 characters long
///
/// # Arguments
///
/// * `slug` - The slug string to validate.
///
/// # Returns
///
/// `Ok(())` if the slug is valid, `Err(message)` with a description of
/// the validation failure otherwise.
///
/// # Example
///
/// ```
/// use cargo_test_catalog::directives::validate_tag_slug;
///
/// // Valid slugs
/// assert!(validate_tag_slug("smoke").is_ok());
/// assert!(validate_tag_slug("regression-test").is_ok());
/// assert!(validate_tag_slug("test_category_1").is_ok());
/// assert!(validate_tag_slug("1-starting-with-digit").is_ok());
///
/// // Invalid slugs
/// assert!(validate_tag_slug("UPPERCASE").is_err());
/// assert!(validate_tag_slug("has space").is_err());
/// assert!(validate_tag_slug("-starts-with-hyphen").is_err());
/// assert!(validate_tag_slug("_starts-with-underscore").is_err());
///
/// // Too long
/// let long_slug = "a".repeat(33);
/// assert!(validate_tag_slug(&long_slug).is_err());
/// ```
pub fn validate_tag_slug(slug: &str) -> Result<(), String> {
    // Check length first
    if slug.is_empty() {
        return Err("slug cannot be empty".to_string());
    }

    if slug.len() > MAX_SLUG_LENGTH {
        return Err(format!(
            "slug exceeds maximum length of {} characters (got {})",
            MAX_SLUG_LENGTH,
            slug.len()
        ));
    }

    // Check first character: must be lowercase letter or digit
    let first = slug.chars().next().unwrap();
    if !first.is_ascii_lowercase() && !first.is_ascii_digit() {
        return Err(format!(
            "slug must start with a lowercase letter or digit, got '{}'",
            first
        ));
    }

    // Check remaining characters: lowercase letters, digits, underscores, hyphens
    for (idx, ch) in slug.chars().enumerate() {
        if !ch.is_ascii_lowercase() && !ch.is_ascii_digit() && ch != '_' && ch != '-' {
            return Err(format!(
                "invalid character '{}' at position {} (allowed: a-z, 0-9, _, -)",
                ch,
                idx + 1
            ));
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    // =========================================================================
    // is_directive_line tests
    // =========================================================================

    /// Verifies is_directive_line detects @tag directives.
    #[test]
    fn test_is_directive_line_tag() {
        assert!(is_directive_line("@tag smoke"));
        assert!(is_directive_line("@tag regression"));
        assert!(is_directive_line("  @tag smoke")); // leading whitespace
        assert!(is_directive_line("@tag <smoke>")); // bracketed value
    }

    /// Verifies is_directive_line detects @owner directives.
    #[test]
    fn test_is_directive_line_owner() {
        assert!(is_directive_line("@owner team-a"));
        assert!(is_directive_line("@owner <platform-team>"));
    }

    /// Verifies is_directive_line detects @ticket directives.
    #[test]
    fn test_is_directive_line_ticket() {
        assert!(is_directive_line("@ticket JIRA-1234"));
        assert!(is_directive_line("@ticket <GH-123>"));
    }

    /// Verifies is_directive_line detects @timeout directives.
    #[test]
    fn test_is_directive_line_timeout() {
        assert!(is_directive_line("@timeout 30s"));
        assert!(is_directive_line("@timeout <5m>"));
    }

    /// Verifies is_directive_line returns false for non-directives.
    #[test]
    fn test_is_directive_line_not_directive() {
        assert!(!is_directive_line("This is not a directive"));
        assert!(!is_directive_line("email@example.com"));
        assert!(!is_directive_line("@unknown_directive foo"));
        assert!(!is_directive_line("@tagline something")); // tagline != tag
        assert!(!is_directive_line(""));
    }

    // =========================================================================
    // parse_directive_line tests
    // =========================================================================

    /// Verifies parse_directive_line extracts @tag name and value.
    #[test]
    fn test_parse_directive_line_tag() {
        assert_eq!(
            parse_directive_line("@tag smoke"),
            Some(("tag".to_string(), "smoke".to_string()))
        );
        assert_eq!(
            parse_directive_line("@tag <smoke>"),
            Some(("tag".to_string(), "smoke".to_string()))
        );
    }

    /// Verifies parse_directive_line extracts @owner name and value.
    #[test]
    fn test_parse_directive_line_owner() {
        assert_eq!(
            parse_directive_line("@owner security-team"),
            Some(("owner".to_string(), "security-team".to_string()))
        );
    }

    /// Verifies parse_directive_line extracts @ticket name and value.
    #[test]
    fn test_parse_directive_line_ticket() {
        assert_eq!(
            parse_directive_line("@ticket JIRA-1234"),
            Some(("ticket".to_string(), "JIRA-1234".to_string()))
        );
    }

    /// Verifies parse_directive_line extracts @timeout name and value.
    #[test]
    fn test_parse_directive_line_timeout() {
        assert_eq!(
            parse_directive_line("@timeout 30s"),
            Some(("timeout".to_string(), "30s".to_string()))
        );
        assert_eq!(
            parse_directive_line("@timeout 5m"),
            Some(("timeout".to_string(), "5m".to_string()))
        );
    }

    /// Verifies parse_directive_line returns None for directives without value.
    #[test]
    fn test_parse_directive_line_no_value() {
        assert_eq!(parse_directive_line("@tag"), None);
        assert_eq!(parse_directive_line("@tag "), None);
    }

    /// Verifies parse_directive_line returns None for non-directives.
    #[test]
    fn test_parse_directive_line_not_directive() {
        assert_eq!(parse_directive_line("not a directive"), None);
        assert_eq!(parse_directive_line("@unknown foo"), None);
    }

    // =========================================================================
    // validate_tag_slug tests
    // =========================================================================

    /// Verifies validate_tag_slug accepts valid lowercase-alphanumeric slugs.
    #[test]
    fn test_validate_tag_slug_valid() {
        assert!(validate_tag_slug("smoke").is_ok());
        assert!(validate_tag_slug("regression").is_ok());
        assert!(validate_tag_slug("slow").is_ok());
        assert!(validate_tag_slug("test-category").is_ok());
        assert!(validate_tag_slug("test_category").is_ok());
        assert!(validate_tag_slug("123-numeric-start").is_ok());
        assert!(validate_tag_slug("a").is_ok()); // minimum length
        assert!(validate_tag_slug("a".repeat(32).as_str()).is_ok()); // max length
    }

    /// Verifies validate_tag_slug rejects slugs starting with invalid chars.
    #[test]
    fn test_validate_tag_slug_invalid_start() {
        let result = validate_tag_slug("-invalid");
        assert!(result.is_err());
        assert!(result.unwrap_err().contains("must start with"));

        let result = validate_tag_slug("_invalid");
        assert!(result.is_err());
        assert!(result.unwrap_err().contains("must start with"));

        let result = validate_tag_slug("Invalid");
        assert!(result.is_err());
        assert!(result.unwrap_err().contains("must start with"));
    }

    /// Verifies validate_tag_slug rejects slugs with invalid characters.
    #[test]
    fn test_validate_tag_slug_invalid_chars() {
        let result = validate_tag_slug("has space");
        assert!(result.is_err());
        assert!(result.unwrap_err().contains("invalid character"));

        let result = validate_tag_slug("hasUpperCase");
        assert!(result.is_err());
        assert!(result.unwrap_err().contains("invalid character"));

        let result = validate_tag_slug("has@symbol");
        assert!(result.is_err());
        assert!(result.unwrap_err().contains("invalid character"));
    }

    /// Verifies validate_tag_slug rejects slugs exceeding 32 characters.
    #[test]
    fn test_validate_tag_slug_too_long() {
        let long_slug = "a".repeat(33);
        let result = validate_tag_slug(&long_slug);
        assert!(result.is_err());
        assert!(result.unwrap_err().contains("exceeds maximum length"));
    }

    /// Verifies validate_tag_slug rejects empty slugs.
    #[test]
    fn test_validate_tag_slug_empty() {
        let result = validate_tag_slug("");
        assert!(result.is_err());
        assert!(result.unwrap_err().contains("cannot be empty"));
    }

    // =========================================================================
    // parse_directives tests
    // =========================================================================

    /// Verifies parse_directives extracts single @tag directive.
    #[test]
    fn test_parse_directives_single_tag() {
        let docs = "Test summary.\n@tag smoke\n\nDetails here.";
        let result = parse_directives(docs);

        assert_eq!(result.directives.tags, vec!["smoke"]);
        assert!(result.directives.owner.is_none());
        assert!(result.directives.ticket.is_none());
        assert!(result.directives.timeout.is_none());
        assert!(result.errors.is_empty());
    }

    /// Verifies parse_directives collects multiple @tag directives.
    #[test]
    fn test_parse_directives_multiple_tags() {
        let docs = "@tag smoke\n@tag regression\n@tag slow";
        let result = parse_directives(docs);

        assert_eq!(result.directives.tags, vec!["smoke", "regression", "slow"]);
        assert!(result.errors.is_empty());
    }

    /// Verifies parse_directives extracts all directive types.
    #[test]
    fn test_parse_directives_all_types() {
        let docs = "Test summary.\n\
                    @tag auth\n\
                    @tag smoke\n\
                    @owner security-team\n\
                    @ticket JIRA-1234\n\
                    @timeout 30s\n\
                    \n\
                    More details.";
        let result = parse_directives(docs);

        assert_eq!(result.directives.tags, vec!["auth", "smoke"]);
        assert_eq!(result.directives.owner, Some("security-team".to_string()));
        assert_eq!(result.directives.ticket, Some("JIRA-1234".to_string()));
        assert_eq!(result.directives.timeout, Some("30s".to_string()));
        assert!(result.errors.is_empty());
    }

    /// Verifies parse_directives removes directive lines from cleaned docs.
    #[test]
    fn test_parse_directives_cleaned_docs() {
        let docs = "Test summary.\n@tag smoke\n\nDetails here.";
        let result = parse_directives(docs);

        let cleaned = result.cleaned_docs.unwrap();
        assert!(cleaned.contains("Test summary."));
        assert!(cleaned.contains("Details here."));
        assert!(!cleaned.contains("@tag"));
        assert!(!cleaned.contains("smoke"));
    }

    /// Verifies parse_directives reports errors for invalid tag slugs.
    #[test]
    fn test_parse_directives_invalid_slug() {
        let docs = "@tag InvalidSlug\n@tag valid-slug";
        let result = parse_directives(docs);

        // Both tags are still added
        assert_eq!(result.directives.tags.len(), 2);

        // But there's an error for the invalid one
        assert_eq!(result.errors.len(), 1);
        assert_eq!(result.errors[0].directive, "tag");
        assert!(result.errors[0].message.contains("must start with"));
    }

    /// Verifies last @owner value wins when multiple present.
    #[test]
    fn test_parse_directives_owner_overwrite() {
        let docs = "@owner team-a\n@owner team-b";
        let result = parse_directives(docs);

        // Last value wins
        assert_eq!(result.directives.owner, Some("team-b".to_string()));
    }

    /// Verifies cleaned_docs is None when all lines are directives.
    #[test]
    fn test_parse_directives_empty_after_cleanup() {
        let docs = "@tag smoke\n@owner team";
        let result = parse_directives(docs);

        // All lines were directives, so cleaned_docs should be None
        assert!(result.cleaned_docs.is_none());
    }

    /// Verifies unknown directives are kept in cleaned docs.
    #[test]
    fn test_parse_directives_unknown_ignored() {
        let docs = "Summary.\n@unknown foo\n@tag smoke";
        let result = parse_directives(docs);

        // Unknown directive is not in any field
        assert_eq!(result.directives.tags, vec!["smoke"]);
        assert!(result.directives.owner.is_none());

        // The @unknown line should be kept in cleaned_docs since we
        // only remove known directives
        // Actually, based on is_directive_line, unknown directives return false,
        // so they stay in cleaned_docs
        let cleaned = result.cleaned_docs.unwrap();
        assert!(cleaned.contains("@unknown foo"));
    }

    /// Verifies parse_directives handles spec example correctly.
    #[test]
    fn test_parse_directives_example_from_spec() {
        let docs = "Test that validates user authentication.\n\
                    @tag auth\n\
                    @tag smoke\n\
                    @owner security-team\n\
                    @timeout 10s\n\
                    \n\
                    This test verifies the authentication flow works correctly.";
        let result = parse_directives(docs);

        assert_eq!(result.directives.tags, vec!["auth", "smoke"]);
        assert_eq!(result.directives.owner, Some("security-team".to_string()));
        assert_eq!(result.directives.timeout, Some("10s".to_string()));
        assert!(result.directives.ticket.is_none());
        assert!(result.errors.is_empty());

        let cleaned = result.cleaned_docs.unwrap();
        assert!(cleaned.contains("Test that validates user authentication."));
        assert!(cleaned.contains("This test verifies the authentication flow works correctly."));
        assert!(!cleaned.contains("@tag"));
        assert!(!cleaned.contains("@owner"));
        assert!(!cleaned.contains("@timeout"));
    }

    /// Verifies parse_directives preserves paragraph structure in docs.
    #[test]
    fn test_parse_directives_preserves_paragraph_structure() {
        let docs = "Summary line.\n\nFirst paragraph.\n\n@tag smoke\n\nSecond paragraph.";
        let result = parse_directives(docs);

        let cleaned = result.cleaned_docs.unwrap();
        assert!(cleaned.contains("Summary line."));
        assert!(cleaned.contains("First paragraph."));
        assert!(cleaned.contains("Second paragraph."));
    }
}
