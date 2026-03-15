// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Path classifier for the Windows sandbox.
//!
//! Categorizes filesystem paths into one of several categories:
//! - **Workspace**: Full overlay (writable, session-local, discarded at teardown)
//! - **CacheOverlay**: Overlay-backed cache (host reads pass through, writes session-local)
//! - **ReadOnlyPassthrough**: Read-only passthrough after policy approval
//! - **PersistentCarveOut**: Explicit direct host read/write (opt-in persistent carve-out)
//! - **Blacklisted**: Always denied
//! - **Unknown**: Not yet classified (will be determined by supervisor)
//!
//! Classification uses normalized path prefix matching (case-insensitive) with
//! the following priority order:
//! 1. Blacklisted (highest) -- always denied
//! 2. Cache overlay -- pre-approved as overlay-backed
//! 3. Persistent carve-out -- explicit `--rw` paths
//! 4. Unknown (default) -- supervisor will decide

#![deny(clippy::unwrap_used, clippy::expect_used)]

use crate::cache_paths::ResolvedCache;

/// Category of a path in the sandbox.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PathCategory {
    /// Full overlay (workspace). Writable, session-local, discarded at teardown.
    Workspace,
    /// Overlay-backed cache. Host reads pass through, writes stay session-local.
    CacheOverlay,
    /// Read-only passthrough after policy approval.
    ReadOnlyPassthrough,
    /// Explicit direct host read/write (opt-in persistent carve-out).
    PersistentCarveOut,
    /// Always denied.
    Blacklisted,
    /// Not yet classified (will be determined by supervisor).
    Unknown,
}

impl std::fmt::Display for PathCategory {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PathCategory::Workspace => write!(f, "workspace"),
            PathCategory::CacheOverlay => write!(f, "cache-overlay"),
            PathCategory::ReadOnlyPassthrough => write!(f, "read-only-passthrough"),
            PathCategory::PersistentCarveOut => write!(f, "persistent-carve-out"),
            PathCategory::Blacklisted => write!(f, "blacklisted"),
            PathCategory::Unknown => write!(f, "unknown"),
        }
    }
}

/// Classifier that determines the category of a filesystem path.
///
/// Uses normalized path prefix matching (case-insensitive) to classify paths.
/// Priority order: blacklisted > cache overlay > persistent carve-out > unknown.
#[derive(Debug, Clone)]
pub struct PathClassifier {
    /// Resolved cache overlay paths (pre-approved as overlay-backed).
    /// Each entry is (normalized_path, name).
    cache_paths: Vec<(String, String)>,
    /// Machine-scope blacklist paths (normalized).
    blacklist_paths: Vec<String>,
    /// Persistent carve-out paths (normalized), from explicit `--rw` flags.
    persistent_paths: Vec<String>,
}

impl PathClassifier {
    /// Create a new empty classifier.
    pub fn new() -> Self {
        Self {
            cache_paths: Vec::new(),
            blacklist_paths: Vec::new(),
            persistent_paths: Vec::new(),
        }
    }

    /// Create a classifier with the given configuration.
    pub fn with_config(
        cache_paths: Vec<ResolvedCache>,
        blacklist: Vec<String>,
        persistent: Vec<String>,
    ) -> Self {
        Self {
            cache_paths: cache_paths
                .into_iter()
                .map(|c| (normalize_path(&c.path), c.name))
                .collect(),
            blacklist_paths: blacklist.into_iter().map(|p| normalize_path(&p)).collect(),
            persistent_paths: persistent.into_iter().map(|p| normalize_path(&p)).collect(),
        }
    }

    /// Classify a filesystem path.
    ///
    /// Uses normalized case-insensitive prefix matching with the following
    /// priority order:
    /// 1. **Blacklisted** (check first) -- always denied
    /// 2. **CacheOverlay** -- pre-approved as overlay-backed cache
    /// 3. **PersistentCarveOut** -- explicit `--rw` persistent paths
    /// 4. **Unknown** (default) -- supervisor will decide
    pub fn classify(&self, path: &str) -> PathCategory {
        let normalized = normalize_path(path);

        // 1. Check blacklist first
        if self.matches_any(&normalized, &self.blacklist_paths) {
            return PathCategory::Blacklisted;
        }

        // 2. Check cache paths
        if self.matches_any_pair(&normalized, &self.cache_paths) {
            return PathCategory::CacheOverlay;
        }

        // 3. Check persistent carve-outs
        if self.matches_any(&normalized, &self.persistent_paths) {
            return PathCategory::PersistentCarveOut;
        }

        // 4. Default
        PathCategory::Unknown
    }

    /// Get the name of the cache that matches a path, if any.
    pub fn cache_name(&self, path: &str) -> Option<&str> {
        let normalized = normalize_path(path);
        for (cache_path, name) in &self.cache_paths {
            if path_matches(&normalized, cache_path) {
                return Some(name.as_str());
            }
        }
        None
    }

    /// Check if a normalized path matches any pattern in the list.
    fn matches_any(&self, normalized: &str, patterns: &[String]) -> bool {
        patterns.iter().any(|p| path_matches(normalized, p))
    }

    /// Check if a normalized path matches any pattern in the (path, name) list.
    fn matches_any_pair(&self, normalized: &str, patterns: &[(String, String)]) -> bool {
        patterns.iter().any(|(p, _)| path_matches(normalized, p))
    }
}

impl Default for PathClassifier {
    fn default() -> Self {
        Self::new()
    }
}

/// Check if a path matches a pattern using exact or directory-prefix matching.
///
/// A pattern matches if:
/// - The path equals the pattern exactly, OR
/// - The path starts with the pattern followed by a backslash (directory prefix)
fn path_matches(normalized_path: &str, normalized_pattern: &str) -> bool {
    if normalized_path == normalized_pattern {
        return true;
    }

    let prefix = if normalized_pattern.ends_with('\\') {
        normalized_pattern.to_string()
    } else {
        format!("{normalized_pattern}\\")
    };

    normalized_path.starts_with(&prefix)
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cache_paths::ResolvedCache;

    fn make_classifier() -> PathClassifier {
        PathClassifier::with_config(
            vec![
                ResolvedCache {
                    name: "Cargo".to_string(),
                    path: r"C:\Users\test\.cargo".to_string(),
                },
                ResolvedCache {
                    name: "npm".to_string(),
                    path: r"C:\Users\test\AppData\Roaming\npm-cache".to_string(),
                },
            ],
            vec![
                r"C:\ProgramData\chocolatey".to_string(),
                r"C:\Windows\Installer".to_string(),
            ],
            vec![r"D:\persistent\data".to_string()],
        )
    }

    #[test]
    fn test_classify_blacklisted_exact() {
        let classifier = make_classifier();
        assert_eq!(
            classifier.classify(r"C:\ProgramData\chocolatey"),
            PathCategory::Blacklisted
        );
    }

    #[test]
    fn test_classify_blacklisted_subpath() {
        let classifier = make_classifier();
        assert_eq!(
            classifier.classify(r"C:\ProgramData\chocolatey\lib\package"),
            PathCategory::Blacklisted
        );
    }

    #[test]
    fn test_classify_blacklisted_case_insensitive() {
        let classifier = make_classifier();
        assert_eq!(
            classifier.classify(r"c:\programdata\Chocolatey\bin"),
            PathCategory::Blacklisted
        );
    }

    #[test]
    fn test_classify_cache_overlay() {
        let classifier = make_classifier();
        assert_eq!(
            classifier.classify(r"C:\Users\test\.cargo"),
            PathCategory::CacheOverlay
        );
    }

    #[test]
    fn test_classify_cache_overlay_subpath() {
        let classifier = make_classifier();
        assert_eq!(
            classifier.classify(r"C:\Users\test\.cargo\registry\cache"),
            PathCategory::CacheOverlay
        );
    }

    #[test]
    fn test_classify_cache_overlay_npm() {
        let classifier = make_classifier();
        assert_eq!(
            classifier.classify(r"C:\Users\test\AppData\Roaming\npm-cache\some-pkg"),
            PathCategory::CacheOverlay
        );
    }

    #[test]
    fn test_classify_persistent_carveout() {
        let classifier = make_classifier();
        assert_eq!(
            classifier.classify(r"D:\persistent\data"),
            PathCategory::PersistentCarveOut
        );
    }

    #[test]
    fn test_classify_persistent_carveout_subpath() {
        let classifier = make_classifier();
        assert_eq!(
            classifier.classify(r"D:\persistent\data\file.txt"),
            PathCategory::PersistentCarveOut
        );
    }

    #[test]
    fn test_classify_unknown() {
        let classifier = make_classifier();
        assert_eq!(
            classifier.classify(r"C:\random\path\file.txt"),
            PathCategory::Unknown
        );
    }

    #[test]
    fn test_blacklist_wins_over_cache() {
        // If a path is both in cache and blacklist, blacklist wins
        let classifier = PathClassifier::with_config(
            vec![ResolvedCache {
                name: "test".to_string(),
                path: r"C:\blocked\cache".to_string(),
            }],
            vec![r"C:\blocked".to_string()],
            vec![],
        );
        assert_eq!(
            classifier.classify(r"C:\blocked\cache\file"),
            PathCategory::Blacklisted
        );
    }

    #[test]
    fn test_cache_name() {
        let classifier = make_classifier();
        assert_eq!(
            classifier.cache_name(r"C:\Users\test\.cargo\registry"),
            Some("Cargo")
        );
        assert_eq!(classifier.cache_name(r"C:\random\path"), None);
    }

    #[test]
    fn test_empty_classifier() {
        let classifier = PathClassifier::new();
        assert_eq!(
            classifier.classify(r"C:\anything"),
            PathCategory::Unknown
        );
    }

    #[test]
    fn test_path_category_display() {
        assert_eq!(PathCategory::Workspace.to_string(), "workspace");
        assert_eq!(PathCategory::CacheOverlay.to_string(), "cache-overlay");
        assert_eq!(PathCategory::Blacklisted.to_string(), "blacklisted");
        assert_eq!(PathCategory::Unknown.to_string(), "unknown");
    }

    #[test]
    fn test_no_false_prefix_match() {
        // "C:\cargox" should NOT match a cache path for "C:\cargo"
        let classifier = PathClassifier::with_config(
            vec![ResolvedCache {
                name: "Cargo".to_string(),
                path: r"C:\cargo".to_string(),
            }],
            vec![],
            vec![],
        );
        assert_eq!(
            classifier.classify(r"C:\cargox\something"),
            PathCategory::Unknown
        );
        assert_eq!(
            classifier.classify(r"C:\cargo\something"),
            PathCategory::CacheOverlay
        );
    }
}
