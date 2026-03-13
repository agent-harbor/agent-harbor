// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Command similarity algorithms for loop detection.
//!
//! This module provides functions for comparing commands to determine if they
//! are similar enough to be considered "the same" for loop detection purposes.
//! The primary algorithm used is Levenshtein distance, normalized to a 0-1 range.
//!
//! # Normalization
//!
//! Before comparing commands, they are normalized by:
//! - Trimming leading/trailing whitespace
//! - Converting to lowercase
//! - Collapsing multiple spaces to single spaces
//!
//! This ensures that trivial differences don't cause commands to be treated
//! as different when they're semantically the same.
//!
//! # Similarity Threshold
//!
//! The default similarity threshold is 95% (0.95), meaning commands with
//! less than 5% character difference are considered "the same". This handles
//! minor typos and formatting differences while still distinguishing
//! meaningfully different commands.
//!
//! # Example
//!
//! ```
//! use ah_loop_detector::similarity::{command_similarity, normalize_command};
//!
//! // Normalize commands before comparison
//! let cmd1 = normalize_command("  Git Status  ");
//! let cmd2 = normalize_command("git status");
//! assert_eq!(cmd1, cmd2);
//!
//! // Calculate similarity
//! let sim = command_similarity("git status", "git  status");
//! assert!(sim >= 0.95);
//! ```

/// Default similarity threshold for considering commands as "the same".
/// Commands with similarity >= this value are treated as identical for loop detection.
///
/// A threshold of 0.95 means less than 5% character difference.
pub const DEFAULT_SIMILARITY_THRESHOLD: f64 = 0.95;

/// Calculates the Levenshtein distance between two strings.
///
/// Levenshtein distance is the minimum number of single-character edits
/// (insertions, deletions, or substitutions) required to change one string
/// into another.
///
/// # Algorithm
///
/// Uses the Wagner-Fischer dynamic programming algorithm with O(m*n) time
/// and O(min(m,n)) space complexity.
///
/// # Arguments
///
/// * `a` - First string
/// * `b` - Second string
///
/// # Returns
///
/// The Levenshtein distance as an unsigned integer.
///
/// # Example
///
/// ```
/// use ah_loop_detector::similarity::levenshtein_distance;
///
/// assert_eq!(levenshtein_distance("kitten", "sitting"), 3);
/// assert_eq!(levenshtein_distance("", "test"), 4);
/// assert_eq!(levenshtein_distance("same", "same"), 0);
/// ```
///
/// # References
///
/// - <https://en.wikipedia.org/wiki/Levenshtein_distance>
/// - <https://en.wikipedia.org/wiki/Wagner%E2%80%93Fischer_algorithm>
#[must_use]
pub fn levenshtein_distance(a: &str, b: &str) -> usize {
    // Edge cases
    if a.is_empty() {
        return b.chars().count();
    }
    if b.is_empty() {
        return a.chars().count();
    }
    if a == b {
        return 0;
    }

    // Convert to char vectors for proper Unicode handling
    let a_chars: Vec<char> = a.chars().collect();
    let b_chars: Vec<char> = b.chars().collect();

    let m = a_chars.len();
    let n = b_chars.len();

    // Optimize space by only keeping two rows
    // We'll iterate over the shorter string in the inner loop
    let (short, long) = if m <= n {
        (&a_chars, &b_chars)
    } else {
        (&b_chars, &a_chars)
    };

    let short_len = short.len();

    // Previous and current rows
    let mut prev_row: Vec<usize> = (0..=short_len).collect();
    let mut curr_row: Vec<usize> = vec![0; short_len + 1];

    for (i, long_char) in long.iter().enumerate() {
        curr_row[0] = i + 1;

        for (j, short_char) in short.iter().enumerate() {
            let cost = if long_char == short_char { 0 } else { 1 };

            // Minimum of:
            // - deletion (from previous row)
            // - insertion (from current row, previous column)
            // - substitution (from previous row, previous column + cost)
            curr_row[j + 1] = (prev_row[j + 1] + 1).min(curr_row[j] + 1).min(prev_row[j] + cost);
        }

        std::mem::swap(&mut prev_row, &mut curr_row);
    }

    prev_row[short_len]
}

/// Calculates the normalized Levenshtein similarity between two strings.
///
/// The similarity is normalized to a value between 0.0 and 1.0, where:
/// - 1.0 means the strings are identical
/// - 0.0 means maximum possible difference
///
/// # Formula
///
/// `similarity = 1.0 - (distance / max_length)`
///
/// where `distance` is the Levenshtein distance and `max_length` is the
/// length of the longer string.
///
/// # Arguments
///
/// * `a` - First string
/// * `b` - Second string
///
/// # Returns
///
/// A similarity score between 0.0 and 1.0.
///
/// # Example
///
/// ```
/// use ah_loop_detector::similarity::normalized_levenshtein;
///
/// assert_eq!(normalized_levenshtein("same", "same"), 1.0);
/// assert!(normalized_levenshtein("cat", "hat") > 0.6);
/// assert!(normalized_levenshtein("abc", "xyz") < 0.5);
/// ```
#[must_use]
pub fn normalized_levenshtein(a: &str, b: &str) -> f64 {
    // Empty strings edge case
    if a.is_empty() && b.is_empty() {
        return 1.0;
    }

    let distance = levenshtein_distance(a, b);
    let max_len = a.chars().count().max(b.chars().count());

    if max_len == 0 {
        return 1.0;
    }

    1.0 - (distance as f64 / max_len as f64)
}

/// Normalizes a command string for comparison.
///
/// Normalization includes:
/// - Trimming leading and trailing whitespace
/// - Converting to lowercase
/// - Collapsing multiple spaces to single spaces
///
/// This ensures that trivial formatting differences don't affect similarity
/// calculations.
///
/// # Arguments
///
/// * `command` - The command string to normalize.
///
/// # Returns
///
/// The normalized command string.
///
/// # Example
///
/// ```
/// use ah_loop_detector::similarity::normalize_command;
///
/// assert_eq!(normalize_command("  Git Status  "), "git status");
/// assert_eq!(normalize_command("ls  -la"), "ls -la");
/// assert_eq!(normalize_command("CARGO BUILD"), "cargo build");
/// ```
#[must_use]
pub fn normalize_command(command: &str) -> String {
    // Trim, lowercase, and collapse whitespace
    let trimmed = command.trim().to_lowercase();

    // Collapse multiple spaces to single space
    let mut result = String::with_capacity(trimmed.len());
    let mut prev_was_space = false;

    for c in trimmed.chars() {
        if c.is_whitespace() {
            if !prev_was_space {
                result.push(' ');
                prev_was_space = true;
            }
        } else {
            result.push(c);
            prev_was_space = false;
        }
    }

    result
}

/// Calculates the similarity between two commands after normalization.
///
/// This is the primary function for comparing commands in loop detection.
/// It normalizes both commands and then calculates their similarity using
/// the Levenshtein algorithm.
///
/// # Arguments
///
/// * `cmd1` - First command string
/// * `cmd2` - Second command string
///
/// # Returns
///
/// A similarity score between 0.0 and 1.0.
///
/// # Example
///
/// ```
/// use ah_loop_detector::similarity::command_similarity;
///
/// // Identical commands
/// assert_eq!(command_similarity("git status", "git status"), 1.0);
///
/// // Commands with whitespace differences
/// assert!(command_similarity("git  status", "git status") >= 0.95);
///
/// // Commands with case differences
/// assert_eq!(command_similarity("GIT STATUS", "git status"), 1.0);
///
/// // Different commands
/// assert!(command_similarity("git status", "cargo build") < 0.5);
/// ```
#[must_use]
pub fn command_similarity(cmd1: &str, cmd2: &str) -> f64 {
    let normalized1 = normalize_command(cmd1);
    let normalized2 = normalize_command(cmd2);

    normalized_levenshtein(&normalized1, &normalized2)
}

/// Checks if two commands are similar enough to be considered "the same".
///
/// Uses the default similarity threshold of 95%.
///
/// # Arguments
///
/// * `cmd1` - First command string
/// * `cmd2` - Second command string
///
/// # Returns
///
/// `true` if the commands are similar enough, `false` otherwise.
///
/// # Example
///
/// ```
/// use ah_loop_detector::similarity::commands_are_same;
///
/// assert!(commands_are_same("git status", "git status"));
/// assert!(commands_are_same("git  status", "git status"));
/// assert!(!commands_are_same("git status", "cargo build"));
/// ```
#[must_use]
pub fn commands_are_same(cmd1: &str, cmd2: &str) -> bool {
    command_similarity(cmd1, cmd2) >= DEFAULT_SIMILARITY_THRESHOLD
}

/// Checks if two commands are similar enough using a custom threshold.
///
/// # Arguments
///
/// * `cmd1` - First command string
/// * `cmd2` - Second command string
/// * `threshold` - Minimum similarity score (0.0 to 1.0)
///
/// # Returns
///
/// `true` if similarity >= threshold, `false` otherwise.
#[must_use]
pub fn commands_are_same_with_threshold(cmd1: &str, cmd2: &str, threshold: f64) -> bool {
    command_similarity(cmd1, cmd2) >= threshold
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_levenshtein_empty_strings() {
        assert_eq!(levenshtein_distance("", ""), 0);
        assert_eq!(levenshtein_distance("", "abc"), 3);
        assert_eq!(levenshtein_distance("abc", ""), 3);
    }

    #[test]
    fn test_levenshtein_identical() {
        assert_eq!(levenshtein_distance("hello", "hello"), 0);
        assert_eq!(levenshtein_distance("test", "test"), 0);
    }

    #[test]
    fn test_levenshtein_basic() {
        // Classic examples
        assert_eq!(levenshtein_distance("kitten", "sitting"), 3);
        assert_eq!(levenshtein_distance("saturday", "sunday"), 3);
        assert_eq!(levenshtein_distance("flaw", "lawn"), 2);
    }

    #[test]
    fn test_levenshtein_single_char() {
        assert_eq!(levenshtein_distance("a", "b"), 1);
        assert_eq!(levenshtein_distance("a", "a"), 0);
        assert_eq!(levenshtein_distance("a", "ab"), 1);
    }

    #[test]
    fn test_levenshtein_unicode() {
        // Unicode should be handled correctly
        assert_eq!(levenshtein_distance("cafe", "cafe"), 0);
        assert_eq!(levenshtein_distance("hello", "hallo"), 1);
    }

    #[test]
    fn test_normalized_levenshtein_identical() {
        assert_eq!(normalized_levenshtein("same", "same"), 1.0);
        assert_eq!(normalized_levenshtein("", ""), 1.0);
    }

    #[test]
    fn test_normalized_levenshtein_different() {
        let sim = normalized_levenshtein("abc", "def");
        assert!(sim < 1.0);
        assert!(sim >= 0.0);
    }

    #[test]
    fn test_normalized_levenshtein_range() {
        // Similarity should always be between 0 and 1
        for (a, b) in &[
            ("hello", "world"),
            ("a", "b"),
            ("test", "testing"),
            ("", "a"),
        ] {
            let sim = normalized_levenshtein(a, b);
            assert!((0.0..=1.0).contains(&sim), "sim={sim} for ({a}, {b})");
        }
    }

    #[test]
    fn test_normalize_command_trim() {
        assert_eq!(normalize_command("  test  "), "test");
        assert_eq!(normalize_command("\t\ntest\t\n"), "test");
    }

    #[test]
    fn test_normalize_command_lowercase() {
        assert_eq!(normalize_command("GIT STATUS"), "git status");
        assert_eq!(normalize_command("Cargo Build"), "cargo build");
    }

    #[test]
    fn test_normalize_command_collapse_whitespace() {
        assert_eq!(normalize_command("ls  -la"), "ls -la");
        assert_eq!(
            normalize_command("git   status   --short"),
            "git status --short"
        );
    }

    #[test]
    fn test_normalize_command_combined() {
        assert_eq!(
            normalize_command("  GIT   STATUS  --SHORT  "),
            "git status --short"
        );
    }

    #[test]
    fn test_command_similarity_identical() {
        assert_eq!(command_similarity("git status", "git status"), 1.0);
    }

    #[test]
    fn test_command_similarity_normalized() {
        // After normalization, these should be identical
        assert_eq!(command_similarity("git status", "GIT STATUS"), 1.0);
        assert_eq!(command_similarity("git  status", "git status"), 1.0);
        assert_eq!(command_similarity("  git status  ", "git status"), 1.0);
    }

    #[test]
    fn test_command_similarity_threshold() {
        // Commands with minor differences should be above threshold
        let sim = command_similarity("git status --short", "git status --short ");
        assert!(sim >= DEFAULT_SIMILARITY_THRESHOLD);

        // Very different commands should be below threshold
        let sim = command_similarity("git status", "cargo build");
        assert!(sim < DEFAULT_SIMILARITY_THRESHOLD);
    }

    #[test]
    fn test_commands_are_same() {
        assert!(commands_are_same("git status", "git status"));
        assert!(commands_are_same("Git Status", "git status"));
        assert!(commands_are_same("git  status", "git status"));
        assert!(!commands_are_same("git status", "cargo build"));
    }

    #[test]
    fn test_commands_are_same_with_threshold() {
        // With low threshold, more commands match
        assert!(commands_are_same_with_threshold("git", "got", 0.5));

        // With high threshold, fewer commands match
        assert!(!commands_are_same_with_threshold("git", "got", 0.95));
    }

    #[test]
    fn test_five_percent_difference() {
        // Test that <5% difference is considered the same
        // The threshold is 95%, so we need similarity >= 0.95

        // Exact match
        let sim = command_similarity("git status", "git status");
        assert!(sim >= 0.95);

        // One extra space in a 10-char command
        // After normalization, extra spaces are collapsed, so it should be 100%
        let sim = command_similarity("git status", "git  status");
        assert!(sim >= 0.95);

        // A longer command where one character change is <5%
        // "git status --porcelain" is 22 chars, 1 char change = ~4.5% difference
        let sim = command_similarity("git status --porcelain", "git status --porcetain");
        assert!(sim >= 0.95, "sim = {sim}");

        // Two character change in a shorter string (11 chars) = ~18% difference
        // This should NOT be considered the same
        let sim = command_similarity("git statusx", "git statusy");
        // 11 chars, 1 char diff = ~91% similar, which is less than 95%
        assert!(
            sim < 0.95,
            "Different commands should be distinguishable: sim = {sim}"
        );
    }
}
