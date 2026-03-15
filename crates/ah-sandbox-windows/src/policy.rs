// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Policy store with layered scopes for the Windows sandbox supervisor.
//!
//! Policies are evaluated in priority order:
//! 1. Session (highest) -- transient overrides for the current session
//! 2. User -- persisted per-user across sessions
//! 3. Project -- persisted per-project
//! 4. Organization (lowest) -- organization-wide defaults
//!
//! Path matching supports:
//! - Exact path match (case-insensitive on Windows)
//! - Directory prefix match (approving `C:\Users\` allows `C:\Users\foo.txt`)

use ah_sandbox_supervisor_proto::{Decision, PolicyScope};
use std::collections::HashMap;
use std::path::Path;

/// Layered policy store for filesystem access decisions.
///
/// Each layer is a map from normalized path patterns to decisions.
/// Higher-priority layers override lower-priority layers.
#[derive(Debug, Clone)]
pub struct PolicyStore {
    /// Session-level overrides (highest priority).
    session: HashMap<String, Decision>,
    /// User-level persistent policies.
    user: HashMap<String, Decision>,
    /// Project-level policies.
    project: HashMap<String, Decision>,
    /// Organization-level policies (lowest priority).
    org: HashMap<String, Decision>,
}

impl PolicyStore {
    /// Create an empty policy store.
    pub fn new() -> Self {
        Self {
            session: HashMap::new(),
            user: HashMap::new(),
            project: HashMap::new(),
            org: HashMap::new(),
        }
    }

    /// Evaluate a path against the policy store.
    ///
    /// Returns the decision from the highest-priority layer that has a
    /// matching policy, or `None` if no policy matches (unknown path).
    ///
    /// Matching is case-insensitive and supports directory prefix matching:
    /// a policy for `C:\Users\` also matches `C:\Users\foo\bar.txt`.
    pub fn evaluate(&self, path: &str) -> Option<Decision> {
        let normalized = normalize_path(path);

        // Check layers in priority order
        for layer in [&self.session, &self.user, &self.project, &self.org] {
            if let Some(decision) = find_matching_policy(layer, &normalized) {
                return Some(decision);
            }
        }

        None
    }

    /// Add a policy at a specific scope.
    pub fn add(&mut self, path: &str, decision: Decision, scope: PolicyScope) {
        let normalized = normalize_path(path);
        let layer = match scope {
            PolicyScope::Session => &mut self.session,
            PolicyScope::User => &mut self.user,
            PolicyScope::Project => &mut self.project,
            PolicyScope::Organization => &mut self.org,
        };
        layer.insert(normalized, decision);
    }

    /// Remove a policy at a specific scope.
    pub fn remove(&mut self, path: &str, scope: PolicyScope) {
        let normalized = normalize_path(path);
        let layer = match scope {
            PolicyScope::Session => &mut self.session,
            PolicyScope::User => &mut self.user,
            PolicyScope::Project => &mut self.project,
            PolicyScope::Organization => &mut self.org,
        };
        layer.remove(&normalized);
    }

    /// Get a reference to the session-level policies.
    pub fn session_policies(&self) -> &HashMap<String, Decision> {
        &self.session
    }

    /// Get a reference to the user-level policies.
    pub fn user_policies(&self) -> &HashMap<String, Decision> {
        &self.user
    }

    /// Load persisted user-scope policies from a JSON file.
    ///
    /// The file format is a JSON object mapping path patterns to decisions.
    pub fn load_user_policies(
        path: &Path,
    ) -> Result<HashMap<String, Decision>, PolicyStoreError> {
        let content = std::fs::read_to_string(path).map_err(PolicyStoreError::Io)?;
        let policies: HashMap<String, Decision> =
            serde_json::from_str(&content).map_err(PolicyStoreError::Json)?;
        Ok(policies)
    }

    /// Save user-scope policies to a JSON file.
    pub fn save_user_policies(&self, path: &Path) -> Result<(), PolicyStoreError> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(PolicyStoreError::Io)?;
        }
        let json =
            serde_json::to_string_pretty(&self.user).map_err(PolicyStoreError::Json)?;
        std::fs::write(path, json).map_err(PolicyStoreError::Io)?;
        Ok(())
    }

    /// Load user policies from a file and merge them into this store.
    pub fn load_and_merge_user_policies(
        &mut self,
        path: &Path,
    ) -> Result<(), PolicyStoreError> {
        let policies = Self::load_user_policies(path)?;
        for (p, d) in policies {
            self.user.insert(p, d);
        }
        Ok(())
    }
}

impl Default for PolicyStore {
    fn default() -> Self {
        Self::new()
    }
}

/// Errors that can occur during policy store operations.
#[derive(Debug)]
pub enum PolicyStoreError {
    /// I/O error reading or writing policy files.
    Io(std::io::Error),
    /// JSON serialization/deserialization error.
    Json(serde_json::Error),
}

impl std::fmt::Display for PolicyStoreError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PolicyStoreError::Io(e) => write!(f, "policy store I/O error: {e}"),
            PolicyStoreError::Json(e) => write!(f, "policy store JSON error: {e}"),
        }
    }
}

impl std::error::Error for PolicyStoreError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            PolicyStoreError::Io(e) => Some(e),
            PolicyStoreError::Json(e) => Some(e),
        }
    }
}

/// Normalize a path for case-insensitive comparison.
///
/// - Converts to uppercase (Windows paths are case-insensitive)
/// - Normalizes path separators to backslash
/// - Removes trailing backslash (except for root paths like `C:\`)
fn normalize_path(path: &str) -> String {
    let mut normalized = path.to_ascii_uppercase().replace('/', "\\");

    // Remove trailing backslash unless it's a root path like "C:\"
    if normalized.len() > 3 && normalized.ends_with('\\') {
        normalized.pop();
    }

    normalized
}

/// Find a matching policy in a layer using exact match or directory prefix match.
fn find_matching_policy(
    layer: &HashMap<String, Decision>,
    normalized_path: &str,
) -> Option<Decision> {
    // 1. Exact match
    if let Some(decision) = layer.get(normalized_path) {
        return Some(decision.clone());
    }

    // 2. Directory prefix match — find the longest matching prefix.
    //    A policy for "C:\USERS" matches "C:\USERS\FOO\BAR.TXT" because
    //    the path starts with the policy path followed by a backslash.
    let mut best_match: Option<(&str, &Decision)> = None;

    for (pattern, decision) in layer {
        let pattern_with_sep = if pattern.ends_with('\\') {
            pattern.to_string()
        } else {
            format!("{pattern}\\")
        };

        if normalized_path.starts_with(&pattern_with_sep) {
            match best_match {
                Some((prev_pattern, _)) if pattern.len() <= prev_pattern.len() => {
                    // Keep the longer (more specific) match
                }
                _ => {
                    best_match = Some((pattern, decision));
                }
            }
        }
    }

    best_match.map(|(_, decision)| decision.clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_exact_match() {
        let mut store = PolicyStore::new();
        store.add(
            r"C:\Users\test\file.txt",
            Decision::Allow,
            PolicyScope::Session,
        );

        let result = store.evaluate(r"C:\Users\test\file.txt");
        assert!(result.is_some());
        assert!(result.map_or(false, |d| d.is_allow()));
    }

    #[test]
    fn test_case_insensitive_match() {
        let mut store = PolicyStore::new();
        store.add(
            r"C:\Users\Test\File.txt",
            Decision::Allow,
            PolicyScope::Session,
        );

        let result = store.evaluate(r"c:\users\test\file.txt");
        assert!(result.is_some());
        assert!(result.map_or(false, |d| d.is_allow()));
    }

    #[test]
    fn test_directory_prefix_match() {
        let mut store = PolicyStore::new();
        store.add(r"C:\Users", Decision::Allow, PolicyScope::Session);

        // Files under the directory should match
        let result = store.evaluate(r"C:\Users\test\file.txt");
        assert!(result.is_some());
        assert!(result.map_or(false, |d| d.is_allow()));

        // Paths that merely start with the same prefix but aren't children should NOT match
        let result = store.evaluate(r"C:\UsersExtra\file.txt");
        assert!(result.is_none());
    }

    #[test]
    fn test_directory_prefix_with_trailing_backslash() {
        let mut store = PolicyStore::new();
        store.add(r"C:\test\", Decision::Allow, PolicyScope::Session);

        let result = store.evaluate(r"C:\test\data.txt");
        assert!(result.is_some());
        assert!(result.map_or(false, |d| d.is_allow()));
    }

    #[test]
    fn test_no_match_returns_none() {
        let store = PolicyStore::new();
        let result = store.evaluate(r"C:\random\path.txt");
        assert!(result.is_none());
    }

    #[test]
    fn test_layer_priority() {
        let mut store = PolicyStore::new();

        // Org layer allows
        store.add(
            r"C:\project",
            Decision::Allow,
            PolicyScope::Organization,
        );

        // Session layer denies (higher priority)
        store.add(r"C:\project", Decision::Deny, PolicyScope::Session);

        let result = store.evaluate(r"C:\project\src\main.rs");
        assert!(result.is_some());
        assert!(result.map_or(false, |d| d.is_deny()));
    }

    #[test]
    fn test_user_layer_overrides_org() {
        let mut store = PolicyStore::new();

        store.add(
            r"C:\data",
            Decision::Deny,
            PolicyScope::Organization,
        );
        store.add(r"C:\data", Decision::Allow, PolicyScope::User);

        let result = store.evaluate(r"C:\data\file.txt");
        assert!(result.is_some());
        assert!(result.map_or(false, |d| d.is_allow()));
    }

    #[test]
    fn test_most_specific_prefix_wins() {
        let mut store = PolicyStore::new();

        // Allow C:\Users broadly
        store.add(r"C:\Users", Decision::Allow, PolicyScope::Session);
        // Deny C:\Users\secret specifically
        store.add(r"C:\Users\secret", Decision::Deny, PolicyScope::Session);

        // File under the more specific prefix should be denied
        let result = store.evaluate(r"C:\Users\secret\data.txt");
        assert!(result.is_some());
        assert!(result.map_or(false, |d| d.is_deny()));

        // File under the broader prefix should be allowed
        let result = store.evaluate(r"C:\Users\public\data.txt");
        assert!(result.is_some());
        assert!(result.map_or(false, |d| d.is_allow()));
    }

    #[test]
    fn test_remove_policy() {
        let mut store = PolicyStore::new();
        store.add(r"C:\test", Decision::Allow, PolicyScope::Session);

        assert!(store.evaluate(r"C:\test\file.txt").is_some());

        store.remove(r"C:\test", PolicyScope::Session);
        assert!(store.evaluate(r"C:\test\file.txt").is_none());
    }

    #[test]
    fn test_persist_and_load_user_policies() {
        let dir = tempfile::TempDir::new()
            .unwrap_or_else(|e| panic!("failed to create temp dir: {e}"));
        let policy_file = dir.path().join("user_policies.json");

        let mut store = PolicyStore::new();
        store.add(
            r"C:\approved\path",
            Decision::Allow,
            PolicyScope::User,
        );
        store.add(
            r"C:\denied\path",
            Decision::Deny,
            PolicyScope::User,
        );

        store
            .save_user_policies(&policy_file)
            .unwrap_or_else(|e| panic!("save failed: {e}"));

        // Load into a new store
        let mut new_store = PolicyStore::new();
        new_store
            .load_and_merge_user_policies(&policy_file)
            .unwrap_or_else(|e| panic!("load failed: {e}"));

        let result = new_store.evaluate(r"C:\approved\path\file.txt");
        assert!(result.is_some());
        assert!(result.map_or(false, |d| d.is_allow()));

        let result = new_store.evaluate(r"C:\denied\path\file.txt");
        assert!(result.is_some());
        assert!(result.map_or(false, |d| d.is_deny()));
    }

    #[test]
    fn test_normalize_path_forward_slashes() {
        let normalized = normalize_path("C:/Users/test/file.txt");
        assert_eq!(normalized, r"C:\USERS\TEST\FILE.TXT");
    }

    #[test]
    fn test_wildcard_prefix_match() {
        let mut store = PolicyStore::new();
        // Using a prefix pattern like "C:\test" should match any path starting
        // with "C:\test\"
        store.add(r"C:\test", Decision::Allow, PolicyScope::Session);

        assert!(store.evaluate(r"C:\testfile.txt").is_none());
        assert!(store.evaluate(r"C:\test\file.txt").is_some());
    }
}
