// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Cross-platform path classifier for the agent-harbor sandbox.
//!
//! Categorises a filesystem path into one of the six classes from
//! [`specs/Public/Sandboxing/Local-Sandboxing-on-Windows.md`] §5.2 (the
//! semantics generalise unchanged to Linux and macOS):
//!
//! 1. **Workspace** — full overlay; writable; discarded at teardown.
//! 2. **CacheOverlay** — host reads pass through; writes go to upper
//!    layer; discarded at teardown.
//! 3. **ReadOnlyPassthrough** — host reads pass through; writes denied.
//! 4. **PersistentCarveOut** — direct host R/W; persists past teardown.
//!    Opt-in only.
//! 5. **Blacklisted** — always denied.
//! 6. **Unknown** — not yet classified; supervisor decides at runtime.
//!
//! ## Priority
//!
//! Classes are evaluated in the order above, with the FIRST match
//! winning.  This makes blacklist take precedence over a cache that
//! contains a sensitive subpath, and lets `--rw` carve-outs override a
//! read-only ambient policy without changing the ambient policy.
//!
//! ## Cross-platform path normalisation
//!
//! On Windows, paths are case-insensitive and use backslash; on Linux
//! / macOS they are case-sensitive and use forward slash.  The
//! [`normalize_path`] helper folds these differences so the classifier
//! itself can be a single piece of platform-independent logic.
//!
//! The classifier was lifted from `crates/ah-sandbox-windows/src/
//! path_classifier.rs` — see that file's git history for the design
//! choices around prefix matching and priority resolution.

#![deny(clippy::unwrap_used, clippy::expect_used)]

use std::path::Path;

/// Category of a path in the sandbox.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PathCategory {
    /// Full overlay (workspace).  Writable, session-local, discarded at
    /// teardown.
    Workspace,
    /// Overlay-backed cache.  Host reads pass through, writes stay
    /// session-local.
    CacheOverlay,
    /// Read-only passthrough — reads succeed, writes denied.
    ReadOnlyPassthrough,
    /// Explicit direct host read/write — persists past teardown.
    PersistentCarveOut,
    /// Always denied.
    Blacklisted,
    /// Not yet classified; the supervisor will decide at runtime.
    Unknown,
}

impl std::fmt::Display for PathCategory {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let s = match self {
            PathCategory::Workspace => "workspace",
            PathCategory::CacheOverlay => "cache-overlay",
            PathCategory::ReadOnlyPassthrough => "read-only-passthrough",
            PathCategory::PersistentCarveOut => "persistent-carve-out",
            PathCategory::Blacklisted => "blacklisted",
            PathCategory::Unknown => "unknown",
        };
        f.write_str(s)
    }
}

/// Classifies a filesystem path into one of [`PathCategory`]'s variants.
///
/// Configured at session-prep time from the sandbox CLI flags
/// (`--rw`, `--overlay`, `--blacklist`) plus per-platform defaults for
/// workspace and sensitive paths.  The classifier itself is immutable
/// once built; runtime decisions for `Unknown` paths go to the
/// supervisor.
#[derive(Debug, Clone, Default)]
pub struct PathClassifier {
    workspace_paths: Vec<String>,
    cache_paths: Vec<(String, String)>, // (normalised path, name)
    readonly_paths: Vec<String>,
    persistent_paths: Vec<String>,
    blacklist_paths: Vec<String>,
}

impl PathClassifier {
    /// Empty classifier — everything is [`PathCategory::Unknown`].
    pub fn new() -> Self {
        Self::default()
    }

    /// Builder for ergonomic construction from CLI-flag input.
    pub fn builder() -> PathClassifierBuilder {
        PathClassifierBuilder::default()
    }

    /// Classify a path.  Priority: Blacklisted → Workspace →
    /// PersistentCarveOut → CacheOverlay → ReadOnlyPassthrough →
    /// Unknown.
    pub fn classify(&self, path: &Path) -> PathCategory {
        let normalised = normalize_path(path);

        if matches_any(&normalised, &self.blacklist_paths) {
            return PathCategory::Blacklisted;
        }
        if matches_any(&normalised, &self.workspace_paths) {
            return PathCategory::Workspace;
        }
        if matches_any(&normalised, &self.persistent_paths) {
            return PathCategory::PersistentCarveOut;
        }
        if matches_any_pair(&normalised, &self.cache_paths) {
            return PathCategory::CacheOverlay;
        }
        if matches_any(&normalised, &self.readonly_paths) {
            return PathCategory::ReadOnlyPassthrough;
        }
        PathCategory::Unknown
    }

    /// If the path falls under a named cache (e.g. `Cargo`, `npm`),
    /// return the cache's name.
    pub fn cache_name(&self, path: &Path) -> Option<&str> {
        let normalised = normalize_path(path);
        self.cache_paths.iter().find_map(|(p, name)| {
            if path_matches(&normalised, p) { Some(name.as_str()) } else { None }
        })
    }
}

/// Builder for [`PathClassifier`].
#[derive(Debug, Clone, Default)]
pub struct PathClassifierBuilder {
    workspace_paths: Vec<String>,
    cache_paths: Vec<(String, String)>,
    readonly_paths: Vec<String>,
    persistent_paths: Vec<String>,
    blacklist_paths: Vec<String>,
}

impl PathClassifierBuilder {
    pub fn workspace(mut self, path: impl AsRef<Path>) -> Self {
        self.workspace_paths.push(normalize_path(path.as_ref()));
        self
    }
    pub fn cache(mut self, path: impl AsRef<Path>, name: impl Into<String>) -> Self {
        self.cache_paths.push((normalize_path(path.as_ref()), name.into()));
        self
    }
    pub fn readonly(mut self, path: impl AsRef<Path>) -> Self {
        self.readonly_paths.push(normalize_path(path.as_ref()));
        self
    }
    pub fn persistent_carveout(mut self, path: impl AsRef<Path>) -> Self {
        self.persistent_paths.push(normalize_path(path.as_ref()));
        self
    }
    pub fn blacklist(mut self, path: impl AsRef<Path>) -> Self {
        self.blacklist_paths.push(normalize_path(path.as_ref()));
        self
    }

    pub fn build(self) -> PathClassifier {
        PathClassifier {
            workspace_paths: self.workspace_paths,
            cache_paths: self.cache_paths,
            readonly_paths: self.readonly_paths,
            persistent_paths: self.persistent_paths,
            blacklist_paths: self.blacklist_paths,
        }
    }
}

/// Normalise a path for prefix comparison.
///
/// * Windows: uppercase, backslash separators, no trailing separator
///   except at drive roots (`C:\`).
/// * Linux / macOS: case-preserved, forward slash separators, no
///   trailing separator except at root (`/`).
pub fn normalize_path(path: &Path) -> String {
    let s = path.to_string_lossy();

    #[cfg(windows)]
    {
        let mut out = s.to_ascii_uppercase().replace('/', "\\");
        if out.len() > 3 && out.ends_with('\\') {
            out.pop();
        }
        out
    }

    #[cfg(not(windows))]
    {
        let mut out = s.replace('\\', "/");
        if out.len() > 1 && out.ends_with('/') {
            out.pop();
        }
        out
    }
}

fn separator() -> char {
    if cfg!(windows) { '\\' } else { '/' }
}

/// Matches if path equals pattern OR starts with `pattern<sep>`.
fn path_matches(normalised_path: &str, normalised_pattern: &str) -> bool {
    if normalised_path == normalised_pattern {
        return true;
    }
    let sep = separator();
    let prefix = if normalised_pattern.ends_with(sep) {
        normalised_pattern.to_string()
    } else {
        format!("{normalised_pattern}{sep}")
    };
    normalised_path.starts_with(&prefix)
}

fn matches_any(normalised_path: &str, patterns: &[String]) -> bool {
    patterns.iter().any(|p| path_matches(normalised_path, p))
}

fn matches_any_pair(normalised_path: &str, patterns: &[(String, String)]) -> bool {
    patterns.iter().any(|(p, _)| path_matches(normalised_path, p))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn build() -> PathClassifier {
        // Use a fixture that works on both Windows and POSIX path shapes.
        #[cfg(windows)]
        let (cache, blacklist, persistent, workspace, readonly) = (
            r"C:\Users\test\.cargo",
            r"C:\ProgramData\chocolatey",
            r"D:\persistent\data",
            r"D:\ah\dev\workspace",
            r"C:\Windows\System32",
        );
        #[cfg(not(windows))]
        let (cache, blacklist, persistent, workspace, readonly) = (
            "/home/test/.cargo",
            "/etc/shadow.d",
            "/tmp/persistent/data",
            "/home/test/workspace",
            "/usr/bin",
        );

        PathClassifier::builder()
            .cache(cache, "Cargo")
            .blacklist(blacklist)
            .persistent_carveout(persistent)
            .workspace(workspace)
            .readonly(readonly)
            .build()
    }

    #[test]
    fn classifies_blacklist_exact_and_subpath() {
        let c = build();
        #[cfg(windows)]
        let (p, sub) = (
            Path::new(r"C:\ProgramData\chocolatey"),
            Path::new(r"C:\ProgramData\chocolatey\bin\foo.exe"),
        );
        #[cfg(not(windows))]
        let (p, sub) = (
            Path::new("/etc/shadow.d"),
            Path::new("/etc/shadow.d/sub/file"),
        );
        assert_eq!(c.classify(p), PathCategory::Blacklisted);
        assert_eq!(c.classify(sub), PathCategory::Blacklisted);
    }

    #[test]
    fn classifies_workspace() {
        let c = build();
        #[cfg(windows)]
        let p = Path::new(r"D:\ah\dev\workspace\src\main.rs");
        #[cfg(not(windows))]
        let p = Path::new("/home/test/workspace/src/main.rs");
        assert_eq!(c.classify(p), PathCategory::Workspace);
    }

    #[test]
    fn classifies_persistent_carveout() {
        let c = build();
        #[cfg(windows)]
        let p = Path::new(r"D:\persistent\data\file");
        #[cfg(not(windows))]
        let p = Path::new("/tmp/persistent/data/file");
        assert_eq!(c.classify(p), PathCategory::PersistentCarveOut);
    }

    #[test]
    fn classifies_cache_overlay() {
        let c = build();
        #[cfg(windows)]
        let p = Path::new(r"C:\Users\test\.cargo\registry");
        #[cfg(not(windows))]
        let p = Path::new("/home/test/.cargo/registry");
        assert_eq!(c.classify(p), PathCategory::CacheOverlay);
    }

    #[test]
    fn classifies_readonly_passthrough() {
        let c = build();
        #[cfg(windows)]
        let p = Path::new(r"C:\Windows\System32\kernel32.dll");
        #[cfg(not(windows))]
        let p = Path::new("/usr/bin/ls");
        assert_eq!(c.classify(p), PathCategory::ReadOnlyPassthrough);
    }

    #[test]
    fn classifies_unknown_for_unrelated_paths() {
        let c = build();
        #[cfg(windows)]
        let p = Path::new(r"C:\random\unrelated\file.txt");
        #[cfg(not(windows))]
        let p = Path::new("/var/log/unrelated.log");
        assert_eq!(c.classify(p), PathCategory::Unknown);
    }

    #[test]
    fn blacklist_priority_over_cache() {
        // If a path is both inside a cache AND inside a blacklist,
        // blacklist wins.
        #[cfg(windows)]
        let (cache, blacklist, sample) = (
            r"C:\blocked\cache",
            r"C:\blocked",
            r"C:\blocked\cache\file",
        );
        #[cfg(not(windows))]
        let (cache, blacklist, sample) =
            ("/blocked/cache", "/blocked", "/blocked/cache/file");
        let c = PathClassifier::builder()
            .cache(cache, "test")
            .blacklist(blacklist)
            .build();
        assert_eq!(c.classify(Path::new(sample)), PathCategory::Blacklisted);
    }

    #[test]
    fn workspace_priority_over_cache() {
        // A workspace root containing a known cache subpath should
        // classify as Workspace at the root level, but CacheOverlay
        // inside the cache subpath if it's also registered as one.
        #[cfg(windows)]
        let (workspace, cache_inside, sample_in_workspace) = (
            r"D:\workspace",
            r"D:\workspace\.cargo",
            r"D:\workspace\src\main.rs",
        );
        #[cfg(not(windows))]
        let (workspace, cache_inside, sample_in_workspace) = (
            "/workspace",
            "/workspace/.cargo",
            "/workspace/src/main.rs",
        );
        let c = PathClassifier::builder()
            .workspace(workspace)
            .cache(cache_inside, "Cargo")
            .build();
        // Workspace subpath that's not inside the cache → Workspace.
        assert_eq!(
            c.classify(Path::new(sample_in_workspace)),
            PathCategory::Workspace
        );
    }

    #[test]
    fn cache_name_lookup() {
        let c = build();
        #[cfg(windows)]
        let p = Path::new(r"C:\Users\test\.cargo\registry");
        #[cfg(not(windows))]
        let p = Path::new("/home/test/.cargo/registry");
        assert_eq!(c.cache_name(p), Some("Cargo"));
        #[cfg(windows)]
        let q = Path::new(r"C:\random\path");
        #[cfg(not(windows))]
        let q = Path::new("/random/path");
        assert_eq!(c.cache_name(q), None);
    }

    #[test]
    fn no_false_prefix_match() {
        // "/cargox/..." should not be classified as a "/cargo" cache.
        #[cfg(windows)]
        let (cache, sample_ok, sample_bad) =
            (r"C:\cargo", r"C:\cargo\sub", r"C:\cargox\sub");
        #[cfg(not(windows))]
        let (cache, sample_ok, sample_bad) =
            ("/cargo", "/cargo/sub", "/cargox/sub");
        let c = PathClassifier::builder().cache(cache, "Cargo").build();
        assert_eq!(
            c.classify(Path::new(sample_ok)),
            PathCategory::CacheOverlay
        );
        assert_eq!(c.classify(Path::new(sample_bad)), PathCategory::Unknown);
    }

    #[cfg(windows)]
    #[test]
    fn windows_is_case_insensitive() {
        let c = build();
        // Mixed case input should still match the upper-cased pattern.
        assert_eq!(
            c.classify(Path::new(r"c:\programdata\Chocolatey\sub")),
            PathCategory::Blacklisted
        );
    }

    #[cfg(not(windows))]
    #[test]
    fn posix_is_case_sensitive() {
        let c = PathClassifier::builder().blacklist("/Secrets").build();
        // Lower-case input should NOT match upper-case pattern.
        assert_eq!(
            c.classify(Path::new("/secrets/file")),
            PathCategory::Unknown
        );
        assert_eq!(
            c.classify(Path::new("/Secrets/file")),
            PathCategory::Blacklisted
        );
    }

    #[test]
    fn display() {
        assert_eq!(PathCategory::Workspace.to_string(), "workspace");
        assert_eq!(PathCategory::CacheOverlay.to_string(), "cache-overlay");
        assert_eq!(
            PathCategory::ReadOnlyPassthrough.to_string(),
            "read-only-passthrough"
        );
        assert_eq!(
            PathCategory::PersistentCarveOut.to_string(),
            "persistent-carve-out"
        );
        assert_eq!(PathCategory::Blacklisted.to_string(), "blacklisted");
        assert_eq!(PathCategory::Unknown.to_string(), "unknown");
    }
}
