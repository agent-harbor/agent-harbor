// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Interactive prompt pattern matching.
//!
//! This module provides functionality for detecting interactive prompts
//! in process output. When a process is waiting for TTY input, the
//! output often contains recognizable patterns like "[y/n]", "password:",
//! or "Press Enter to continue".
//!
//! # Default Patterns
//!
//! The matcher comes preconfigured with common prompt patterns:
//! - Yes/no prompts: `[y/n]`, `[Y/n]`, `(y/n)`
//! - Password prompts: `password:`, `Password:`, `passphrase:`, `Passphrase:`
//! - Continuation prompts: `Press .* to continue`, `Enter to continue`, `Continue?`
//! - Confirmation prompts: `Are you sure`
//!
//! # Custom Patterns
//!
//! Additional patterns can be added for application-specific prompts:
//!
//! ```
//! use ah_hang_diag::InteractivePatternMatcher;
//!
//! let mut matcher = InteractivePatternMatcher::new();
//!
//! // Add a custom pattern for a specific application
//! matcher.add_pattern(r"Enter your choice:").ok();
//! matcher.add_pattern(r"\[1-9\]:").ok();
//! ```

use regex::Regex;

/// The family an interactive prompt belongs to: the granularity the halt
/// mechanism catalogue ([`crate::halt_mechanisms`], `specs/Halt-Mechanisms.md`)
/// keys its `prompt.*` entries by.
///
/// The individual regexes below are spellings, not mechanisms: `[y/n]` and
/// `(Y/N)` are one halt an investigating agent would describe the same way,
/// and a catalogue entry per spelling would make `known:<mechanism-id>`
/// depend on which capitalisation a tool happened to print. The family is the
/// unit that survives a new spelling being added.
///
/// Every variant must have a catalogue entry; `halt_mechanisms` proves it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum PromptFamily {
    /// A yes/no confirmation in brackets or parentheses.
    YesNo,
    /// A password or passphrase prompt, including SSH's and a PIN.
    Password,
    /// `sudo`'s own password prompt: a privilege escalation, which the
    /// secret input path treats differently from an ordinary password.
    PrivilegeEscalation,
    /// "Press … to continue" and its variants: a pager or a pause.
    Continuation,
    /// A free-form "are you sure" / "proceed?" confirmation.
    Confirmation,
    /// A version-control tool waiting for a commit message.
    CommitMessage,
    /// A confirmation before a destructive action (overwrite, delete,
    /// replace).
    DestructiveAction,
    /// A pattern an operator added through `[anti_halting]
    /// interactive_patterns`. It has no built-in regex: the family exists so
    /// a halt caught only by a configured pattern is still a catalogued
    /// mechanism rather than a novel one.
    Configured,
}

impl PromptFamily {
    /// Every family, in catalogue order.
    ///
    /// The halt mechanism catalogue ([`crate::halt_mechanisms`]) keys one
    /// `prompt.*` entry per variant and proves the two agree. A variant added
    /// here must be added to this list: `code` is an exhaustive `match`, so
    /// it does not compile without one, and the catalogue test then requires
    /// its entry.
    pub const ALL: &'static [PromptFamily] = &[
        PromptFamily::YesNo,
        PromptFamily::Password,
        PromptFamily::PrivilegeEscalation,
        PromptFamily::Continuation,
        PromptFamily::Confirmation,
        PromptFamily::CommitMessage,
        PromptFamily::DestructiveAction,
        PromptFamily::Configured,
    ];

    /// The closed-vocabulary code, the second half of the family's catalogue
    /// id (`prompt.<code>`).
    #[must_use]
    pub fn code(self) -> &'static str {
        match self {
            PromptFamily::YesNo => "yes_no",
            PromptFamily::Password => "password",
            PromptFamily::PrivilegeEscalation => "privilege_escalation",
            PromptFamily::Continuation => "continuation",
            PromptFamily::Confirmation => "confirmation",
            PromptFamily::CommitMessage => "commit_message",
            PromptFamily::DestructiveAction => "destructive_action",
            PromptFamily::Configured => "configured",
        }
    }
}

/// Default patterns for detecting interactive prompts, each tagged with the
/// [`PromptFamily`] it is a spelling of.
///
/// These patterns cover the most common types of interactive prompts:
/// - Yes/no confirmation prompts
/// - Password and passphrase prompts
/// - Continuation prompts
/// - General confirmation prompts
///
/// All patterns are compiled at construction time.
/// [`PromptFamily::Configured`] appears here with no pattern of its own: it
/// is what `[anti_halting] interactive_patterns` adds at runtime.
const DEFAULT_PROMPTS: &[(PromptFamily, &str)] = &[
    // Yes/no prompts in various formats
    (PromptFamily::YesNo, r"\[y/n\]"),
    (PromptFamily::YesNo, r"\[Y/n\]"),
    (PromptFamily::YesNo, r"\[y/N\]"),
    (PromptFamily::YesNo, r"\[Y/N\]"),
    (PromptFamily::YesNo, r"\(y/n\)"),
    (PromptFamily::YesNo, r"\(Y/n\)"),
    (PromptFamily::YesNo, r"\(y/N\)"),
    (PromptFamily::YesNo, r"\(Y/N\)"),
    // Password prompts (various capitalizations)
    (PromptFamily::Password, r"[Pp]assword\s*:"),
    (PromptFamily::Password, r"[Pp]assphrase\s*:"),
    // SSH-specific prompts
    (PromptFamily::Password, r"Enter passphrase for"),
    (PromptFamily::Password, r"Enter PIN for"),
    // Sudo and privilege escalation
    (PromptFamily::PrivilegeEscalation, r"\[sudo\] password for"),
    // Continuation prompts
    (PromptFamily::Continuation, r"[Pp]ress .* to continue"),
    (PromptFamily::Continuation, r"[Pp]ress [Ee]nter to continue"),
    (PromptFamily::Continuation, r"[Pp]ress any key to continue"),
    // Confirmation prompts
    (PromptFamily::Confirmation, r"[Aa]re you sure"),
    (PromptFamily::Confirmation, r"[Cc]ontinue\s*\?"),
    // Generic prompts
    (PromptFamily::Continuation, r"[Ee]nter to continue"),
    (PromptFamily::Continuation, r"[Tt]ype .* to continue"),
    // Git and version control prompts
    (
        PromptFamily::CommitMessage,
        r"[Pp]lease enter the commit message",
    ),
    (
        PromptFamily::CommitMessage,
        r"[Pp]lease enter a commit message",
    ),
    // Common CLI tool prompts
    (PromptFamily::Confirmation, r"Do you want to continue\?"),
    (PromptFamily::Confirmation, r"Proceed\?"),
    (PromptFamily::DestructiveAction, r"Overwrite\?"),
    (PromptFamily::DestructiveAction, r"Delete\?"),
    (PromptFamily::DestructiveAction, r"Replace\?"),
];

/// A pattern matcher for detecting interactive prompts in process output.
///
/// This struct maintains a list of compiled regular expressions that are
/// used to detect interactive prompts in terminal output. When a match
/// is found, it indicates that the process is likely waiting for user input.
///
/// # Thread Safety
///
/// `InteractivePatternMatcher` is `Send + Sync` and can be safely shared
/// across threads. Pattern matching is performed without locking.
///
/// # Performance
///
/// Patterns are compiled once at construction time. The `matches` method
/// checks patterns in order and returns as soon as a match is found.
///
/// # Example
///
/// ```
/// use ah_hang_diag::InteractivePatternMatcher;
///
/// let matcher = InteractivePatternMatcher::new();
///
/// // Check if output contains an interactive prompt
/// if matcher.matches("Do you want to continue? [y/n]") {
///     println!("Interactive prompt detected!");
/// }
///
/// // Check what pattern matched
/// if let Some(matched) = matcher.find_match("Enter password:") {
///     println!("Matched: {}", matched);
/// }
/// ```
#[derive(Debug)]
pub struct InteractivePatternMatcher {
    /// Compiled regular expressions for pattern matching.
    patterns: Vec<Regex>,
}

impl InteractivePatternMatcher {
    /// Creates a new pattern matcher with the default prompt patterns.
    ///
    /// The default patterns cover common interactive prompts including:
    /// - Yes/no confirmation prompts
    /// - Password and passphrase prompts
    /// - Continuation prompts
    /// - General confirmation prompts
    ///
    /// # Panics
    ///
    /// This method will panic if any of the default patterns fail to compile.
    /// This should never happen since the default patterns are validated at
    /// development time.
    ///
    /// # Example
    ///
    /// ```
    /// use ah_hang_diag::InteractivePatternMatcher;
    ///
    /// let matcher = InteractivePatternMatcher::new();
    /// assert!(matcher.matches("[y/n]"));
    /// ```
    pub fn new() -> Self {
        let mut patterns = Vec::with_capacity(DEFAULT_PROMPTS.len());

        for (_family, pattern) in DEFAULT_PROMPTS {
            // Default patterns are validated at development time, so this
            // should never fail in practice. We use match to avoid unwrap.
            // If a pattern fails to compile (extremely unlikely), we skip it
            // silently rather than failing entirely.
            if let Ok(regex) = Regex::new(pattern) {
                patterns.push(regex);
            }
            // Note: Invalid default patterns would be caught by tests
            // (test_default_patterns_compile), so silent failures here are acceptable.
        }

        Self { patterns }
    }

    /// Creates an empty pattern matcher with no patterns.
    ///
    /// This is useful when you want to configure custom patterns without
    /// including the defaults.
    ///
    /// # Example
    ///
    /// ```
    /// use ah_hang_diag::InteractivePatternMatcher;
    ///
    /// let mut matcher = InteractivePatternMatcher::empty();
    /// matcher.add_pattern(r"custom prompt:").ok();
    /// ```
    pub fn empty() -> Self {
        Self {
            patterns: Vec::new(),
        }
    }

    /// Adds a custom pattern to the matcher.
    ///
    /// The pattern is compiled as a regular expression. If compilation
    /// fails, an error is returned and the pattern is not added.
    ///
    /// # Arguments
    ///
    /// * `pattern` - A regular expression pattern to match
    ///
    /// # Returns
    ///
    /// - `Ok(())` if the pattern was successfully added
    /// - `Err(regex::Error)` if the pattern failed to compile
    ///
    /// # Example
    ///
    /// ```
    /// use ah_hang_diag::InteractivePatternMatcher;
    ///
    /// let mut matcher = InteractivePatternMatcher::new();
    ///
    /// // Add a valid pattern
    /// assert!(matcher.add_pattern(r"Select an option:").is_ok());
    ///
    /// // Invalid regex returns an error
    /// assert!(matcher.add_pattern(r"[invalid").is_err());
    /// ```
    pub fn add_pattern(&mut self, pattern: &str) -> Result<(), regex::Error> {
        let regex = Regex::new(pattern)?;
        self.patterns.push(regex);
        Ok(())
    }

    /// Adds multiple patterns to the matcher.
    ///
    /// Patterns that fail to compile are skipped, and the number of
    /// successfully added patterns is returned.
    ///
    /// # Arguments
    ///
    /// * `patterns` - An iterator of pattern strings
    ///
    /// # Returns
    ///
    /// The number of patterns successfully added.
    pub fn add_patterns<'a>(&mut self, patterns: impl IntoIterator<Item = &'a str>) -> usize {
        let mut count = 0;
        for pattern in patterns {
            if self.add_pattern(pattern).is_ok() {
                count += 1;
            }
        }
        count
    }

    /// Checks if the given text matches any of the configured patterns.
    ///
    /// This method checks patterns in order and returns as soon as a
    /// match is found for efficiency.
    ///
    /// # Arguments
    ///
    /// * `output` - The text to check for prompt patterns
    ///
    /// # Returns
    ///
    /// `true` if any pattern matches, `false` otherwise.
    ///
    /// # Example
    ///
    /// ```
    /// use ah_hang_diag::InteractivePatternMatcher;
    ///
    /// let matcher = InteractivePatternMatcher::new();
    ///
    /// assert!(matcher.matches("Install packages? [y/n]"));
    /// assert!(matcher.matches("Enter password:"));
    /// assert!(!matcher.matches("Processing files..."));
    /// ```
    pub fn matches(&self, output: &str) -> bool {
        self.patterns.iter().any(|pattern| pattern.is_match(output))
    }

    /// Finds the first matching pattern in the given text.
    ///
    /// This method is useful for debugging or logging which specific
    /// pattern was triggered.
    ///
    /// # Arguments
    ///
    /// * `output` - The text to check for prompt patterns
    ///
    /// # Returns
    ///
    /// The matched substring if any pattern matches, `None` otherwise.
    ///
    /// # Example
    ///
    /// ```
    /// use ah_hang_diag::InteractivePatternMatcher;
    ///
    /// let matcher = InteractivePatternMatcher::new();
    ///
    /// let matched = matcher.find_match("Enter password: ");
    /// assert!(matched.is_some());
    /// ```
    pub fn find_match<'a>(&self, output: &'a str) -> Option<&'a str> {
        for pattern in &self.patterns {
            if let Some(m) = pattern.find(output) {
                return Some(m.as_str());
            }
        }
        None
    }

    /// Returns all matching substrings in the given text.
    ///
    /// This method finds all matches across all patterns, which can be
    /// useful for detailed analysis of output containing multiple prompts.
    ///
    /// # Arguments
    ///
    /// * `output` - The text to check for prompt patterns
    ///
    /// # Returns
    ///
    /// A vector of all matched substrings.
    pub fn find_all_matches<'a>(&self, output: &'a str) -> Vec<&'a str> {
        let mut matches = Vec::new();
        for pattern in &self.patterns {
            for m in pattern.find_iter(output) {
                matches.push(m.as_str());
            }
        }
        matches
    }

    /// Returns the number of configured patterns.
    ///
    /// This includes both default patterns and any custom patterns added
    /// via `add_pattern`.
    pub fn pattern_count(&self) -> usize {
        self.patterns.len()
    }

    /// Clears all patterns from the matcher.
    ///
    /// After calling this, the matcher will not match any text until
    /// new patterns are added.
    pub fn clear(&mut self) {
        self.patterns.clear();
    }
}

impl Default for InteractivePatternMatcher {
    fn default() -> Self {
        Self::new()
    }
}

impl Clone for InteractivePatternMatcher {
    fn clone(&self) -> Self {
        // We need to clone the patterns, but Regex doesn't implement Clone
        // directly. We serialize the patterns to strings and recompile.
        let mut new_patterns = Vec::with_capacity(self.patterns.len());
        for pattern in &self.patterns {
            // pattern.as_str() gives us the original regex string
            if let Ok(regex) = Regex::new(pattern.as_str()) {
                new_patterns.push(regex);
            }
        }
        Self {
            patterns: new_patterns,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_default_patterns_compile() {
        // All default patterns should compile without error
        for (_family, pattern) in DEFAULT_PROMPTS {
            let result = Regex::new(pattern);
            assert!(
                result.is_ok(),
                "Default pattern '{}' failed to compile: {:?}",
                pattern,
                result.err()
            );
        }
    }

    #[test]
    fn test_new_creates_matcher_with_patterns() {
        let matcher = InteractivePatternMatcher::new();
        assert!(matcher.pattern_count() > 0);
    }

    #[test]
    fn test_empty_creates_empty_matcher() {
        let matcher = InteractivePatternMatcher::empty();
        assert_eq!(matcher.pattern_count(), 0);
        assert!(!matcher.matches("anything"));
    }

    #[test]
    fn test_interactive_pattern_yn() {
        let matcher = InteractivePatternMatcher::new();

        // Various yes/no prompt formats
        assert!(matcher.matches("[y/n]"));
        assert!(matcher.matches("[Y/n]"));
        assert!(matcher.matches("(y/n)"));
        assert!(matcher.matches("Continue? [y/n]"));
        assert!(matcher.matches("Do you want to proceed? (Y/n)"));

        // Should not match arbitrary text
        assert!(!matcher.matches("Processing..."));
        assert!(!matcher.matches("yn"));
    }

    #[test]
    fn test_interactive_pattern_password() {
        let matcher = InteractivePatternMatcher::new();

        // Password prompts
        assert!(matcher.matches("password:"));
        assert!(matcher.matches("Password:"));
        assert!(matcher.matches("Enter password:"));
        assert!(matcher.matches("Password: "));

        // Passphrase prompts
        assert!(matcher.matches("passphrase:"));
        assert!(matcher.matches("Passphrase:"));
        assert!(matcher.matches("Enter passphrase for key:"));

        // Should not match partial words
        assert!(!matcher.matches("passwords are secret"));
    }

    #[test]
    fn test_interactive_pattern_continue() {
        let matcher = InteractivePatternMatcher::new();

        // Continuation prompts
        assert!(matcher.matches("Continue?"));
        assert!(matcher.matches("Do you want to continue?"));
        assert!(matcher.matches("Press Enter to continue"));
        assert!(matcher.matches("Press any key to continue"));

        // Should not match unrelated text
        assert!(!matcher.matches("Continuing operation..."));
    }

    #[test]
    fn test_interactive_pattern_confirmation() {
        let matcher = InteractivePatternMatcher::new();

        // Confirmation prompts
        assert!(matcher.matches("Are you sure?"));
        assert!(matcher.matches("Are you sure you want to delete?"));
        assert!(matcher.matches("are you sure"));

        // Should not match arbitrary text
        assert!(!matcher.matches("I am sure"));
    }

    #[test]
    fn test_add_pattern() {
        let mut matcher = InteractivePatternMatcher::empty();

        // Add a valid pattern
        assert!(matcher.add_pattern(r"custom prompt:").is_ok());
        assert_eq!(matcher.pattern_count(), 1);
        assert!(matcher.matches("custom prompt:"));

        // Add an invalid pattern
        assert!(matcher.add_pattern(r"[invalid").is_err());
        assert_eq!(matcher.pattern_count(), 1);
    }

    #[test]
    fn test_add_patterns() {
        let mut matcher = InteractivePatternMatcher::empty();

        let patterns = [r"prompt1:", r"prompt2:", r"[invalid"];
        let added = matcher.add_patterns(patterns.iter().copied());

        // Should add 2 valid patterns
        assert_eq!(added, 2);
        assert_eq!(matcher.pattern_count(), 2);
    }

    #[test]
    fn test_find_match() {
        let matcher = InteractivePatternMatcher::new();

        // Find the matched substring
        let matched = matcher.find_match("Enter password: ");
        assert!(matched.is_some());

        // No match
        let not_matched = matcher.find_match("Processing...");
        assert!(not_matched.is_none());
    }

    #[test]
    fn test_find_all_matches() {
        let mut matcher = InteractivePatternMatcher::empty();
        let _ = matcher.add_pattern(r"prompt");
        let _ = matcher.add_pattern(r"password:");

        let text = "prompt: Enter password: confirm";
        let matches = matcher.find_all_matches(text);

        assert_eq!(matches.len(), 2);
        assert!(matches.contains(&"prompt"));
        assert!(matches.contains(&"password:"));
    }

    #[test]
    fn test_clear() {
        let mut matcher = InteractivePatternMatcher::new();
        assert!(matcher.pattern_count() > 0);

        matcher.clear();
        assert_eq!(matcher.pattern_count(), 0);
        assert!(!matcher.matches("[y/n]"));
    }

    #[test]
    fn test_clone() {
        let original = InteractivePatternMatcher::new();
        let cloned = original.clone();

        // Both should have the same number of patterns
        assert_eq!(original.pattern_count(), cloned.pattern_count());

        // Both should match the same text
        assert!(original.matches("[y/n]"));
        assert!(cloned.matches("[y/n]"));
    }

    #[test]
    fn test_default() {
        let default = InteractivePatternMatcher::default();
        let explicit = InteractivePatternMatcher::new();

        assert_eq!(default.pattern_count(), explicit.pattern_count());
    }

    #[test]
    fn test_budget_enforcement() {
        // Test that matching returns partial results when budget expires
        // This is more of a conceptual test showing how the matcher would
        // be used with time budgets
        let matcher = InteractivePatternMatcher::new();

        // Even with many patterns, matching should be fast
        let start = std::time::Instant::now();
        for _ in 0..1000 {
            let _ = matcher.matches("Some text with password: prompt");
        }
        let elapsed = start.elapsed();

        // 1000 iterations should complete well under 200ms (L0 budget)
        assert!(
            elapsed.as_millis() < 200,
            "Pattern matching took too long: {:?}",
            elapsed
        );
    }

    #[test]
    fn test_sudo_password_prompt() {
        let matcher = InteractivePatternMatcher::new();

        assert!(matcher.matches("[sudo] password for user:"));
    }

    #[test]
    fn test_ssh_passphrase_prompt() {
        let matcher = InteractivePatternMatcher::new();

        assert!(matcher.matches("Enter passphrase for /home/user/.ssh/id_rsa:"));
    }

    #[test]
    fn test_git_commit_prompt() {
        let matcher = InteractivePatternMatcher::new();

        // Git commit message prompts
        assert!(matcher.matches("Please enter the commit message for your changes."));
    }

    #[test]
    fn test_common_cli_prompts() {
        let matcher = InteractivePatternMatcher::new();

        // Common CLI tool prompts
        assert!(matcher.matches("Do you want to continue? [Y/n]"));
        assert!(matcher.matches("Proceed? [y/N]"));
        assert!(matcher.matches("Overwrite file.txt? [y/n]"));
        assert!(matcher.matches("Delete these files? [y/n]"));
    }
}
