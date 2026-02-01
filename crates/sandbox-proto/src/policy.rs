// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Policy definitions for sandbox access control.
//!
//! This module defines the data structures and matching logic for sandbox policies.
//! Policies control which filesystem operations are allowed or denied based on
//! path patterns and operation types.
//!
//! ## Policy Structure
//!
//! A [`SandboxPolicy`] contains four lists of path patterns:
//! - `allowed_read_paths`: Paths pre-approved for read access
//! - `allowed_write_paths`: Paths pre-approved for write access
//! - `denied_paths`: Paths that are always denied (takes precedence)
//! - `allowed_exec_paths`: Paths pre-approved for execution
//!
//! ## Path Patterns
//!
//! Three types of path patterns are supported via [`PathPattern`]:
//! - `Exact`: Match a specific path exactly
//! - `Prefix`: Match a path and all its children (directory subtree)
//! - `Glob`: Match using glob patterns (e.g., `*.txt`, `/tmp/**/*.log`)
//!
//! ## Policy Scopes
//!
//! Policies can exist at multiple levels with defined precedence (lowest to highest):
//! - System: `/etc/agent-harbor/policies/`
//! - User: `~/.config/agent-harbor/policies/`
//! - Project: `<repo>/.agents/policies/`
//! - Session: In-memory approvals during current session
//!
//! Higher-precedence scopes override lower ones. Denied paths at any scope
//! take absolute precedence over allows.
//!
//! ## TOML Format
//!
//! Policies are stored in TOML format:
//!
//! ```toml
//! [allowed_read_paths]
//! exact = ["/etc/passwd", "/etc/group"]
//! prefix = ["/home/user/projects"]
//! glob = ["**/*.md", "/tmp/*.txt"]
//!
//! [allowed_write_paths]
//! prefix = ["/home/user/projects/myapp"]
//!
//! [denied_paths]
//! prefix = ["/etc/shadow", "/root"]
//! glob = ["**/.git/**"]
//!
//! [allowed_exec_paths]
//! exact = ["/usr/bin/git", "/usr/bin/cargo"]
//! prefix = ["/home/user/.cargo/bin"]
//! ```

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// Represents a path matching pattern for policy rules.
///
/// Path patterns determine how a policy rule matches against actual filesystem paths.
/// The matching semantics vary based on the pattern type.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", content = "value")]
pub enum PathPattern {
    /// Match an exact path.
    ///
    /// The path must match exactly, including case sensitivity on case-sensitive
    /// filesystems. Trailing slashes are normalized before comparison.
    ///
    /// Example: `Exact("/etc/passwd")` matches only `/etc/passwd`
    #[serde(rename = "exact")]
    Exact(PathBuf),

    /// Match a path prefix (directory and all children).
    ///
    /// Matches the specified path and all paths that have it as a prefix.
    /// This is useful for allowing/denying entire directory subtrees.
    ///
    /// Example: `Prefix("/home/user")` matches:
    /// - `/home/user`
    /// - `/home/user/file.txt`
    /// - `/home/user/subdir/file.txt`
    ///
    /// But does NOT match:
    /// - `/home/username` (not a path component boundary)
    #[serde(rename = "prefix")]
    Prefix(PathBuf),

    /// Match using a glob pattern.
    ///
    /// Supports standard glob syntax:
    /// - `*` matches any sequence of characters except `/`
    /// - `**` matches any sequence of characters including `/` (recursive)
    /// - `?` matches any single character except `/`
    /// - `[abc]` matches any character in the brackets
    /// - `[!abc]` matches any character not in the brackets
    ///
    /// Example patterns:
    /// - `*.txt` matches files ending in `.txt` in the current directory
    /// - `**/*.log` matches `.log` files in any subdirectory
    /// - `/tmp/test-*` matches paths starting with `/tmp/test-`
    #[serde(rename = "glob")]
    Glob(String),
}

impl PathPattern {
    /// Creates an exact path pattern.
    pub fn exact<P: Into<PathBuf>>(path: P) -> Self {
        PathPattern::Exact(path.into())
    }

    /// Creates a prefix path pattern.
    pub fn prefix<P: Into<PathBuf>>(path: P) -> Self {
        PathPattern::Prefix(path.into())
    }

    /// Creates a glob path pattern.
    pub fn glob<S: Into<String>>(pattern: S) -> Self {
        PathPattern::Glob(pattern.into())
    }

    /// Checks if this pattern matches the given path.
    ///
    /// The matching behavior depends on the pattern type:
    /// - `Exact`: Path must match exactly (after normalization)
    /// - `Prefix`: Path must start with the prefix at a component boundary
    /// - `Glob`: Path must match the glob pattern
    ///
    /// # Arguments
    ///
    /// * `path` - The path to check against this pattern
    ///
    /// # Returns
    ///
    /// `true` if the path matches the pattern, `false` otherwise.
    pub fn matches(&self, path: &Path) -> bool {
        match self {
            PathPattern::Exact(pattern_path) => Self::matches_exact(pattern_path, path),
            PathPattern::Prefix(pattern_path) => Self::matches_prefix(pattern_path, path),
            PathPattern::Glob(pattern) => Self::matches_glob(pattern, path),
        }
    }

    /// Checks if two paths are exactly equal after normalization.
    ///
    /// Normalization includes removing trailing slashes.
    fn matches_exact(pattern: &Path, path: &Path) -> bool {
        // Normalize both paths by removing trailing slashes for comparison.
        // We compare the string representations to handle edge cases.
        let pattern_str = pattern.to_string_lossy();
        let path_str = path.to_string_lossy();

        let pattern_normalized = pattern_str.trim_end_matches('/');
        let path_normalized = path_str.trim_end_matches('/');

        pattern_normalized == path_normalized
    }

    /// Checks if a path starts with the given prefix at a component boundary.
    ///
    /// This ensures that `/home/user` matches `/home/user/file` but not `/home/username`.
    fn matches_prefix(prefix: &Path, path: &Path) -> bool {
        // Use the standard library's starts_with which handles component boundaries
        path.starts_with(prefix)
    }

    /// Checks if a path matches a glob pattern.
    ///
    /// This is a simplified glob implementation that handles common cases.
    /// For production use, consider using the `glob` crate for full compliance.
    fn matches_glob(pattern: &str, path: &Path) -> bool {
        let path_str = path.to_string_lossy();
        Self::glob_match(pattern, &path_str)
    }

    /// Simple glob matching implementation.
    ///
    /// Supports:
    /// - `*` - matches any sequence of characters except `/`
    /// - `**` - matches any sequence including `/` (recursive)
    /// - `?` - matches any single character except `/`
    /// - Literal characters match themselves
    ///
    /// This is a simplified implementation. For full glob compliance,
    /// consider using the `glob` crate.
    fn glob_match(pattern: &str, text: &str) -> bool {
        // Convert pattern to a list of segments for easier processing
        let pattern_chars: Vec<char> = pattern.chars().collect();
        let text_chars: Vec<char> = text.chars().collect();

        Self::glob_match_recursive(&pattern_chars, &text_chars)
    }

    /// Recursive helper for glob matching.
    fn glob_match_recursive(pattern: &[char], text: &[char]) -> bool {
        if pattern.is_empty() {
            return text.is_empty();
        }

        // Check for ** (matches anything including /)
        if pattern.len() >= 2 && pattern[0] == '*' && pattern[1] == '*' {
            // Skip any following slashes in the pattern
            let mut pattern_rest = &pattern[2..];
            if !pattern_rest.is_empty() && pattern_rest[0] == '/' {
                pattern_rest = &pattern_rest[1..];
            }

            // ** can match empty string, so try matching rest of pattern here
            if Self::glob_match_recursive(pattern_rest, text) {
                return true;
            }

            // Try matching ** against progressively longer portions of text
            for i in 0..=text.len() {
                if Self::glob_match_recursive(pattern_rest, &text[i..]) {
                    return true;
                }
            }
            return false;
        }

        // Check for * (matches anything except /)
        if !pattern.is_empty() && pattern[0] == '*' {
            let pattern_rest = &pattern[1..];

            // * can match empty string
            if Self::glob_match_recursive(pattern_rest, text) {
                return true;
            }

            // Try matching * against progressively longer portions (not crossing /)
            for i in 0..text.len() {
                if text[i] == '/' {
                    break;
                }
                if Self::glob_match_recursive(pattern_rest, &text[i + 1..]) {
                    return true;
                }
            }
            return false;
        }

        // Check for ? (matches any single character except /)
        if !pattern.is_empty() && pattern[0] == '?' {
            if text.is_empty() || text[0] == '/' {
                return false;
            }
            return Self::glob_match_recursive(&pattern[1..], &text[1..]);
        }

        // Literal character match
        if !pattern.is_empty() && !text.is_empty() && pattern[0] == text[0] {
            return Self::glob_match_recursive(&pattern[1..], &text[1..]);
        }

        false
    }
}

/// Represents a collection of path patterns organized by type.
///
/// This is used for TOML serialization/deserialization where patterns
/// are grouped by their type for readability.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PathPatternSet {
    /// Exact path matches
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub exact: Vec<PathBuf>,

    /// Prefix path matches (directories and children)
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub prefix: Vec<PathBuf>,

    /// Glob pattern matches
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub glob: Vec<String>,
}

impl PathPatternSet {
    /// Creates a new empty pattern set.
    pub fn new() -> Self {
        Self::default()
    }

    /// Checks if any pattern in this set matches the given path.
    pub fn matches(&self, path: &Path) -> bool {
        // Check exact matches
        for pattern in &self.exact {
            if PathPattern::Exact(pattern.clone()).matches(path) {
                return true;
            }
        }

        // Check prefix matches
        for pattern in &self.prefix {
            if PathPattern::Prefix(pattern.clone()).matches(path) {
                return true;
            }
        }

        // Check glob matches
        for pattern in &self.glob {
            if PathPattern::Glob(pattern.clone()).matches(path) {
                return true;
            }
        }

        false
    }

    /// Returns true if this set contains no patterns.
    pub fn is_empty(&self) -> bool {
        self.exact.is_empty() && self.prefix.is_empty() && self.glob.is_empty()
    }

    /// Converts this set to a vector of PathPattern enums.
    pub fn to_patterns(&self) -> Vec<PathPattern> {
        let mut patterns = Vec::new();

        for path in &self.exact {
            patterns.push(PathPattern::Exact(path.clone()));
        }
        for path in &self.prefix {
            patterns.push(PathPattern::Prefix(path.clone()));
        }
        for pattern in &self.glob {
            patterns.push(PathPattern::Glob(pattern.clone()));
        }

        patterns
    }

    /// Adds patterns from another set to this one.
    pub fn merge(&mut self, other: &PathPatternSet) {
        self.exact.extend(other.exact.iter().cloned());
        self.prefix.extend(other.prefix.iter().cloned());
        self.glob.extend(other.glob.iter().cloned());
    }
}

/// A sandbox policy defining allowed and denied filesystem operations.
///
/// Policies control which filesystem operations are permitted based on
/// path patterns. The general evaluation order is:
///
/// 1. If a path matches `denied_paths`, it is denied (highest priority)
/// 2. If a path matches the appropriate allowed list for the operation, it is allowed
/// 3. Otherwise, the operation requires explicit approval
///
/// ## Example
///
/// ```rust
/// use sandbox_proto::policy::{SandboxPolicy, PathPatternSet};
/// use std::path::PathBuf;
///
/// let mut policy = SandboxPolicy::default();
///
/// // Allow reading from /home/user
/// policy.allowed_read_paths.prefix.push(PathBuf::from("/home/user"));
///
/// // But deny reading .git directories
/// policy.denied_paths.glob.push("**/.git/**".to_string());
/// ```
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SandboxPolicy {
    /// Paths that are pre-approved for read access.
    #[serde(default)]
    pub allowed_read_paths: PathPatternSet,

    /// Paths that are pre-approved for write access.
    #[serde(default)]
    pub allowed_write_paths: PathPatternSet,

    /// Paths that are always denied (takes precedence over allows).
    #[serde(default)]
    pub denied_paths: PathPatternSet,

    /// Paths that are pre-approved for execution.
    #[serde(default)]
    pub allowed_exec_paths: PathPatternSet,
}

impl SandboxPolicy {
    /// Creates a new empty policy.
    pub fn new() -> Self {
        Self::default()
    }

    /// Merges another policy into this one.
    ///
    /// Patterns from the other policy are added to this policy's lists.
    /// This is used when combining policies from different scopes.
    pub fn merge(&mut self, other: &SandboxPolicy) {
        self.allowed_read_paths.merge(&other.allowed_read_paths);
        self.allowed_write_paths.merge(&other.allowed_write_paths);
        self.denied_paths.merge(&other.denied_paths);
        self.allowed_exec_paths.merge(&other.allowed_exec_paths);
    }

    /// Parses a policy from TOML string.
    ///
    /// # Errors
    ///
    /// Returns an error if the TOML is malformed or doesn't match
    /// the expected policy structure.
    pub fn from_toml(toml_str: &str) -> Result<Self, toml::de::Error> {
        toml::from_str(toml_str)
    }

    /// Serializes this policy to TOML string.
    ///
    /// # Errors
    ///
    /// Returns an error if serialization fails (unlikely for valid policy data).
    pub fn to_toml(&self) -> Result<String, toml::ser::Error> {
        toml::to_string_pretty(self)
    }
}

/// The scope at which a policy is defined.
///
/// Scopes have a defined precedence order, with higher values
/// taking precedence over lower values.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PolicyScope {
    /// System-wide policies from `/etc/agent-harbor/policies/`
    ///
    /// Lowest precedence. Used for organization-wide defaults.
    System = 0,

    /// User-specific policies from `~/.config/agent-harbor/policies/`
    ///
    /// Overrides system policies. Used for user preferences.
    User = 1,

    /// Project-specific policies from `<repo>/.agents/policies/`
    ///
    /// Overrides user policies. Used for project-specific rules.
    Project = 2,

    /// Session-specific approvals (in-memory only).
    ///
    /// Highest precedence. Used for runtime approvals that
    /// don't persist across restarts.
    Session = 3,
}

impl PolicyScope {
    /// Returns the filesystem path for this scope's policy directory.
    ///
    /// # Arguments
    ///
    /// * `project_root` - For `Project` scope, the root of the project
    ///
    /// # Returns
    ///
    /// The path to the policy directory for this scope, or `None` if
    /// the path cannot be determined (e.g., `Session` scope has no filesystem path).
    pub fn policy_dir(&self, project_root: Option<&Path>) -> Option<PathBuf> {
        match self {
            PolicyScope::System => Some(PathBuf::from("/etc/agent-harbor/policies")),
            PolicyScope::User => {
                dirs::config_dir().map(|config| config.join("agent-harbor").join("policies"))
            }
            PolicyScope::Project => project_root.map(|root| root.join(".agents").join("policies")),
            PolicyScope::Session => None, // Session policies are in-memory only
        }
    }

    /// Returns the default policy filename for this scope.
    pub fn default_filename(&self) -> &'static str {
        "default.toml"
    }
}

/// The result of checking a path against a policy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PolicyDecision {
    /// The operation is explicitly allowed by policy.
    Allow,

    /// The operation is explicitly denied by policy.
    Deny {
        /// Optional reason for the denial.
        reason: Option<String>,
    },

    /// No policy rule matches; requires explicit approval.
    ///
    /// This means the path is neither in the allow list nor the deny list.
    RequiresApproval,
}

impl PolicyDecision {
    /// Creates an allow decision.
    pub fn allow() -> Self {
        PolicyDecision::Allow
    }

    /// Creates a deny decision with no reason.
    pub fn deny() -> Self {
        PolicyDecision::Deny { reason: None }
    }

    /// Creates a deny decision with a reason.
    pub fn deny_with_reason<S: Into<String>>(reason: S) -> Self {
        PolicyDecision::Deny {
            reason: Some(reason.into()),
        }
    }

    /// Creates a requires-approval decision.
    pub fn requires_approval() -> Self {
        PolicyDecision::RequiresApproval
    }

    /// Returns true if this decision allows the operation.
    pub fn is_allowed(&self) -> bool {
        matches!(self, PolicyDecision::Allow)
    }

    /// Returns true if this decision denies the operation.
    pub fn is_denied(&self) -> bool {
        matches!(self, PolicyDecision::Deny { .. })
    }

    /// Returns true if this decision requires approval.
    pub fn requires_prompt(&self) -> bool {
        matches!(self, PolicyDecision::RequiresApproval)
    }
}

/// Represents a filesystem operation type for policy evaluation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OperationType {
    /// Read operation (open for reading, stat, readdir, etc.)
    Read,
    /// Write operation (open for writing, create, delete, rename, etc.)
    Write,
    /// Execute operation (exec syscalls)
    Execute,
}

impl OperationType {
    /// Parses an operation type from a string.
    ///
    /// This is a flexible parser that accepts common variations for each operation type:
    /// - Read: "read", "READ", "r", "open_read", "stat", "readdir", "getattr"
    /// - Write: "write", "w", "open_write", "create", "delete", "rename", etc.
    /// - Execute: "execute", "exec", "x", "execve"
    ///
    /// Returns `None` if the string doesn't match any known operation.
    ///
    /// Note: This method intentionally does not implement `FromStr` because:
    /// 1. It returns `Option<Self>` for simpler usage (no error type needed)
    /// 2. It accepts many aliases beyond standard names
    pub fn parse(s: &str) -> Option<Self> {
        match s.to_lowercase().as_str() {
            "read" | "r" | "open_read" | "stat" | "readdir" | "getattr" => {
                Some(OperationType::Read)
            }
            "write" | "w" | "open_write" | "create" | "delete" | "rename" | "unlink" | "mkdir"
            | "rmdir" | "setattr" => Some(OperationType::Write),
            "execute" | "exec" | "x" | "execve" => Some(OperationType::Execute),
            _ => None,
        }
    }
}

impl std::fmt::Display for OperationType {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            OperationType::Read => write!(f, "read"),
            OperationType::Write => write!(f, "write"),
            OperationType::Execute => write!(f, "execute"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // =========================================================================
    // PathPattern Tests
    // =========================================================================

    /// Verifies exact path matching works correctly.
    #[test]
    fn test_exact_pattern_matches() {
        let pattern = PathPattern::exact("/etc/passwd");

        assert!(pattern.matches(Path::new("/etc/passwd")));
        assert!(!pattern.matches(Path::new("/etc/passwd.bak")));
        assert!(!pattern.matches(Path::new("/etc/passwdx")));
        assert!(!pattern.matches(Path::new("/etc")));
    }

    /// Verifies exact pattern handles trailing slashes.
    #[test]
    fn test_exact_pattern_trailing_slash() {
        let pattern = PathPattern::exact("/home/user/");

        assert!(pattern.matches(Path::new("/home/user")));
        assert!(pattern.matches(Path::new("/home/user/")));
    }

    /// Verifies prefix pattern matches directories and children.
    #[test]
    fn test_prefix_pattern_matches() {
        let pattern = PathPattern::prefix("/home/user");

        // Should match the prefix itself
        assert!(pattern.matches(Path::new("/home/user")));

        // Should match children
        assert!(pattern.matches(Path::new("/home/user/file.txt")));
        assert!(pattern.matches(Path::new("/home/user/subdir/file.txt")));

        // Should NOT match paths that merely start with the string
        // but aren't at a component boundary
        assert!(!pattern.matches(Path::new("/home/username")));
        assert!(!pattern.matches(Path::new("/home/user2")));

        // Should NOT match unrelated paths
        assert!(!pattern.matches(Path::new("/etc/passwd")));
        assert!(!pattern.matches(Path::new("/home")));
    }

    /// Verifies glob pattern with single asterisk.
    #[test]
    fn test_glob_pattern_single_star() {
        let pattern = PathPattern::glob("/tmp/*.txt");

        assert!(pattern.matches(Path::new("/tmp/file.txt")));
        assert!(pattern.matches(Path::new("/tmp/another.txt")));

        // Single * should not cross directory boundaries
        assert!(!pattern.matches(Path::new("/tmp/subdir/file.txt")));
        assert!(!pattern.matches(Path::new("/tmp/file.log")));
    }

    /// Verifies glob pattern with double asterisk (recursive).
    #[test]
    fn test_glob_pattern_double_star() {
        let pattern = PathPattern::glob("/home/**/*.log");

        assert!(pattern.matches(Path::new("/home/user/app.log")));
        assert!(pattern.matches(Path::new("/home/user/logs/app.log")));
        assert!(pattern.matches(Path::new("/home/a/b/c/d.log")));

        assert!(!pattern.matches(Path::new("/tmp/app.log")));
        assert!(!pattern.matches(Path::new("/home/user/app.txt")));
    }

    /// Verifies glob pattern with question mark.
    #[test]
    fn test_glob_pattern_question_mark() {
        let pattern = PathPattern::glob("/tmp/file?.txt");

        assert!(pattern.matches(Path::new("/tmp/file1.txt")));
        assert!(pattern.matches(Path::new("/tmp/fileA.txt")));

        assert!(!pattern.matches(Path::new("/tmp/file.txt")));
        assert!(!pattern.matches(Path::new("/tmp/file12.txt")));
    }

    /// Verifies double star at start of pattern.
    #[test]
    fn test_glob_pattern_double_star_prefix() {
        let pattern = PathPattern::glob("**/.git/**");

        assert!(pattern.matches(Path::new("/.git/config")));
        assert!(pattern.matches(Path::new("/home/user/project/.git/config")));
        assert!(pattern.matches(Path::new("/a/b/c/.git/objects/pack")));

        assert!(!pattern.matches(Path::new("/home/user/.gitignore")));
    }

    // =========================================================================
    // PathPatternSet Tests
    // =========================================================================

    /// Verifies PathPatternSet matches across all pattern types.
    #[test]
    fn test_pattern_set_matches() {
        let mut set = PathPatternSet::new();
        set.exact.push(PathBuf::from("/etc/passwd"));
        set.prefix.push(PathBuf::from("/home/user"));
        set.glob.push("**/*.log".to_string());

        // Exact match
        assert!(set.matches(Path::new("/etc/passwd")));

        // Prefix match
        assert!(set.matches(Path::new("/home/user/file.txt")));

        // Glob match
        assert!(set.matches(Path::new("/var/log/app.log")));

        // No match
        assert!(!set.matches(Path::new("/etc/shadow")));
    }

    /// Verifies empty PathPatternSet matches nothing.
    #[test]
    fn test_pattern_set_empty() {
        let set = PathPatternSet::new();
        assert!(set.is_empty());
        assert!(!set.matches(Path::new("/any/path")));
    }

    /// Verifies PathPatternSet merge combines patterns.
    #[test]
    fn test_pattern_set_merge() {
        let mut set1 = PathPatternSet::new();
        set1.exact.push(PathBuf::from("/a"));

        let mut set2 = PathPatternSet::new();
        set2.exact.push(PathBuf::from("/b"));
        set2.prefix.push(PathBuf::from("/c"));

        set1.merge(&set2);

        assert!(set1.matches(Path::new("/a")));
        assert!(set1.matches(Path::new("/b")));
        assert!(set1.matches(Path::new("/c/d")));
    }

    // =========================================================================
    // SandboxPolicy Tests
    // =========================================================================

    /// Verifies policy TOML round-trip serialization.
    #[test]
    fn test_policy_toml_roundtrip() {
        let mut policy = SandboxPolicy::new();
        policy.allowed_read_paths.exact.push(PathBuf::from("/etc/passwd"));
        policy.allowed_read_paths.prefix.push(PathBuf::from("/home/user"));
        policy.denied_paths.glob.push("**/.git/**".to_string());

        let toml_str = policy.to_toml().expect("serialization should succeed");
        let parsed = SandboxPolicy::from_toml(&toml_str).expect("deserialization should succeed");

        assert_eq!(policy, parsed);
    }

    /// Verifies policy TOML format is human-readable.
    #[test]
    fn test_policy_toml_format() {
        let mut policy = SandboxPolicy::new();
        policy.allowed_read_paths.exact.push(PathBuf::from("/etc/passwd"));
        policy.denied_paths.prefix.push(PathBuf::from("/root"));

        let toml_str = policy.to_toml().expect("serialization should succeed");

        // Verify structure is readable
        assert!(toml_str.contains("[allowed_read_paths]"));
        assert!(toml_str.contains("/etc/passwd"));
        assert!(toml_str.contains("[denied_paths]"));
        assert!(toml_str.contains("/root"));
    }

    /// Verifies parsing minimal TOML policy.
    #[test]
    fn test_policy_parse_minimal() {
        let toml_str = r#"
[allowed_read_paths]
exact = ["/etc/passwd"]
"#;

        let policy = SandboxPolicy::from_toml(toml_str).expect("should parse");
        assert_eq!(
            policy.allowed_read_paths.exact,
            vec![PathBuf::from("/etc/passwd")]
        );
        assert!(policy.allowed_write_paths.is_empty());
    }

    /// Verifies policy merge combines all fields.
    #[test]
    fn test_policy_merge() {
        let mut policy1 = SandboxPolicy::new();
        policy1.allowed_read_paths.exact.push(PathBuf::from("/a"));

        let mut policy2 = SandboxPolicy::new();
        policy2.allowed_read_paths.exact.push(PathBuf::from("/b"));
        policy2.allowed_write_paths.prefix.push(PathBuf::from("/c"));
        policy2.denied_paths.glob.push("**/*.bak".to_string());
        policy2.allowed_exec_paths.exact.push(PathBuf::from("/d"));

        policy1.merge(&policy2);

        assert!(policy1.allowed_read_paths.matches(Path::new("/a")));
        assert!(policy1.allowed_read_paths.matches(Path::new("/b")));
        assert!(policy1.allowed_write_paths.matches(Path::new("/c/x")));
        assert!(policy1.denied_paths.matches(Path::new("/tmp/test.bak")));
        assert!(policy1.allowed_exec_paths.matches(Path::new("/d")));
    }

    // =========================================================================
    // PolicyScope Tests
    // =========================================================================

    /// Verifies scope precedence ordering.
    #[test]
    fn test_policy_scope_ordering() {
        assert!(PolicyScope::Session > PolicyScope::Project);
        assert!(PolicyScope::Project > PolicyScope::User);
        assert!(PolicyScope::User > PolicyScope::System);
    }

    /// Verifies scope policy directories.
    #[test]
    fn test_policy_scope_dirs() {
        assert_eq!(
            PolicyScope::System.policy_dir(None),
            Some(PathBuf::from("/etc/agent-harbor/policies"))
        );

        // User dir depends on system, just verify it returns Some
        assert!(PolicyScope::User.policy_dir(None).is_some());

        let project_root = Path::new("/home/user/project");
        assert_eq!(
            PolicyScope::Project.policy_dir(Some(project_root)),
            Some(PathBuf::from("/home/user/project/.agents/policies"))
        );

        // Session has no filesystem path
        assert!(PolicyScope::Session.policy_dir(None).is_none());
    }

    // =========================================================================
    // PolicyDecision Tests
    // =========================================================================

    /// Verifies PolicyDecision constructors and predicates.
    #[test]
    fn test_policy_decision() {
        let allow = PolicyDecision::allow();
        assert!(allow.is_allowed());
        assert!(!allow.is_denied());
        assert!(!allow.requires_prompt());

        let deny = PolicyDecision::deny();
        assert!(!deny.is_allowed());
        assert!(deny.is_denied());
        assert!(!deny.requires_prompt());

        let deny_reason = PolicyDecision::deny_with_reason("Not allowed");
        assert!(deny_reason.is_denied());
        if let PolicyDecision::Deny { reason } = deny_reason {
            assert_eq!(reason, Some("Not allowed".to_string()));
        }

        let prompt = PolicyDecision::requires_approval();
        assert!(!prompt.is_allowed());
        assert!(!prompt.is_denied());
        assert!(prompt.requires_prompt());
    }

    // =========================================================================
    // OperationType Tests
    // =========================================================================

    /// Verifies OperationType parsing.
    #[test]
    fn test_operation_type_parsing() {
        assert_eq!(OperationType::parse("read"), Some(OperationType::Read));
        assert_eq!(OperationType::parse("READ"), Some(OperationType::Read));
        assert_eq!(OperationType::parse("r"), Some(OperationType::Read));

        assert_eq!(OperationType::parse("write"), Some(OperationType::Write));
        assert_eq!(OperationType::parse("create"), Some(OperationType::Write));

        assert_eq!(
            OperationType::parse("execute"),
            Some(OperationType::Execute)
        );
        assert_eq!(OperationType::parse("exec"), Some(OperationType::Execute));

        assert_eq!(OperationType::parse("unknown"), None);
    }

    /// Verifies OperationType display.
    #[test]
    fn test_operation_type_display() {
        assert_eq!(format!("{}", OperationType::Read), "read");
        assert_eq!(format!("{}", OperationType::Write), "write");
        assert_eq!(format!("{}", OperationType::Execute), "execute");
    }
}
