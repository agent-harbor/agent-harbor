// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Known Windows package manager cache locations and machine-scope blacklist paths.
//!
//! This module provides a database of well-known cache directories for popular
//! package managers on Windows, plus a list of machine-scope installer paths that
//! should always be denied in the sandbox.
//!
//! Since all paths are already rewritten through the AgentHarborFS overlay, cache
//! directories automatically get overlay semantics (host reads pass through,
//! writes stay session-local, discarded at teardown). This module enables:
//! - **Pre-approving cache directories** so the supervisor doesn't prompt for them
//! - **Blacklisting machine-scope installer paths** so they're always denied
//! - **Detecting installed package managers** and resolving their cache paths

#![deny(clippy::unwrap_used, clippy::expect_used)]

/// A known package manager cache location on Windows.
#[derive(Debug, Clone)]
pub struct CachePathEntry {
    /// Human-readable name (e.g., "Cargo").
    pub name: &'static str,
    /// Primary environment variable that overrides the default path.
    pub env_var: Option<&'static str>,
    /// Default path pattern relative to user profile or absolute.
    /// Uses `%USERPROFILE%`, `%APPDATA%`, `%LOCALAPPDATA%` as placeholders.
    pub default_path: &'static str,
}

/// Well-known Windows package manager cache paths.
pub const KNOWN_CACHES: &[CachePathEntry] = &[
    CachePathEntry {
        name: "Cargo",
        env_var: Some("CARGO_HOME"),
        default_path: r"%USERPROFILE%\.cargo",
    },
    CachePathEntry {
        name: "Rustup",
        env_var: Some("RUSTUP_HOME"),
        default_path: r"%USERPROFILE%\.rustup",
    },
    CachePathEntry {
        name: "npm",
        env_var: Some("npm_config_cache"),
        default_path: r"%APPDATA%\npm-cache",
    },
    CachePathEntry {
        name: "npm-global",
        env_var: None,
        default_path: r"%APPDATA%\npm",
    },
    CachePathEntry {
        name: "pip",
        env_var: Some("PIP_CACHE_DIR"),
        default_path: r"%LOCALAPPDATA%\pip\cache",
    },
    CachePathEntry {
        name: "NuGet",
        env_var: Some("NUGET_PACKAGES"),
        default_path: r"%USERPROFILE%\.nuget\packages",
    },
    CachePathEntry {
        name: "Go modules",
        env_var: Some("GOMODCACHE"),
        default_path: r"%USERPROFILE%\go\pkg\mod",
    },
    CachePathEntry {
        name: "Go cache",
        env_var: Some("GOPATH"),
        default_path: r"%USERPROFILE%\go",
    },
    CachePathEntry {
        name: "Maven",
        env_var: Some("M2_HOME"),
        default_path: r"%USERPROFILE%\.m2",
    },
    CachePathEntry {
        name: "Gradle",
        env_var: Some("GRADLE_USER_HOME"),
        default_path: r"%USERPROFILE%\.gradle",
    },
    CachePathEntry {
        name: "Scoop",
        env_var: Some("SCOOP"),
        default_path: r"%USERPROFILE%\scoop",
    },
    CachePathEntry {
        name: "pnpm",
        env_var: Some("PNPM_HOME"),
        default_path: r"%LOCALAPPDATA%\pnpm-store",
    },
    CachePathEntry {
        name: "yarn",
        env_var: None,
        default_path: r"%LOCALAPPDATA%\Yarn",
    },
    CachePathEntry {
        name: "bun",
        env_var: Some("BUN_INSTALL"),
        default_path: r"%USERPROFILE%\.bun",
    },
];

/// System-scope paths that should be blacklisted (machine-scope installers).
pub const MACHINE_SCOPE_BLACKLIST: &[&str] = &[
    r"%ALLUSERSPROFILE%\chocolatey",
    r"%PROGRAMFILES%\WindowsApps",
    r"C:\Windows\Installer",
    r"%SYSTEMROOT%\Installer",
    r"%PROGRAMDATA%\Package Cache",
];

/// A resolved cache path with its human-readable name.
#[derive(Debug, Clone)]
pub struct ResolvedCache {
    /// Human-readable name of the cache (e.g., "Cargo").
    pub name: String,
    /// Resolved absolute path on this system.
    pub path: String,
}

/// Resolve a path pattern by expanding `%VAR%` environment variable placeholders.
///
/// Scans the pattern for `%...%` sequences and replaces each with the value
/// of the corresponding environment variable. Returns `None` if any referenced
/// environment variable is not set.
pub fn resolve_path(pattern: &str) -> Option<String> {
    let mut result = String::with_capacity(pattern.len());
    let mut chars = pattern.chars().peekable();

    while let Some(ch) = chars.next() {
        if ch == '%' {
            // Collect the variable name until the closing '%'
            let mut var_name = String::new();
            let mut found_close = false;
            for next_ch in chars.by_ref() {
                if next_ch == '%' {
                    found_close = true;
                    break;
                }
                var_name.push(next_ch);
            }
            if !found_close || var_name.is_empty() {
                // Malformed pattern or empty var name
                return None;
            }
            // Look up the environment variable, with cross-platform fallbacks
            // so tests can run on Linux where Windows env vars aren't set.
            let value = std::env::var(&var_name).or_else(|_| match var_name.as_str() {
                "USERPROFILE" => std::env::var("HOME"),
                "LOCALAPPDATA" => std::env::var("XDG_CACHE_HOME")
                    .or_else(|_| std::env::var("HOME").map(|h| format!("{}/.local/share", h))),
                "APPDATA" => std::env::var("XDG_CONFIG_HOME")
                    .or_else(|_| std::env::var("HOME").map(|h| format!("{}/.config", h))),
                _ => Err(std::env::VarError::NotPresent),
            });
            match value {
                Ok(v) => result.push_str(&v),
                Err(_) => return None,
            }
        } else {
            result.push(ch);
        }
    }

    Some(result)
}

/// Resolve all known cache paths for this system.
///
/// For each known cache entry:
/// 1. If the entry has an `env_var` and it is set, use that value directly.
/// 2. Otherwise, resolve the `default_path` pattern by expanding env vars.
/// 3. Skip entries where resolution fails (env var not set).
pub fn resolve_all_cache_paths() -> Vec<ResolvedCache> {
    let mut resolved = Vec::new();

    for entry in KNOWN_CACHES {
        // Try the override env var first
        if let Some(env_var) = entry.env_var {
            if let Ok(value) = std::env::var(env_var) {
                if !value.is_empty() {
                    resolved.push(ResolvedCache {
                        name: entry.name.to_string(),
                        path: value,
                    });
                    continue;
                }
            }
        }

        // Fall back to resolving the default path pattern
        if let Some(path) = resolve_path(entry.default_path) {
            resolved.push(ResolvedCache {
                name: entry.name.to_string(),
                path,
            });
        }
    }

    resolved
}

/// Resolve all machine-scope blacklist paths for this system.
///
/// Expands environment variable placeholders in each blacklist pattern.
/// Entries where resolution fails (env var not set) are skipped.
pub fn resolve_blacklist_paths() -> Vec<String> {
    MACHINE_SCOPE_BLACKLIST
        .iter()
        .filter_map(|pattern| resolve_path(pattern))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_resolve_path_simple_var() {
        // Set a test env var
        std::env::set_var("AH_TEST_RESOLVE_VAR", "C:\\TestValue");
        let result = resolve_path(r"%AH_TEST_RESOLVE_VAR%\subdir");
        assert_eq!(result, Some(r"C:\TestValue\subdir".to_string()));
        std::env::remove_var("AH_TEST_RESOLVE_VAR");
    }

    #[test]
    fn test_resolve_path_multiple_vars() {
        std::env::set_var("AH_TEST_VAR_A", "AAA");
        std::env::set_var("AH_TEST_VAR_B", "BBB");
        let result = resolve_path(r"%AH_TEST_VAR_A%\middle\%AH_TEST_VAR_B%");
        assert_eq!(result, Some(r"AAA\middle\BBB".to_string()));
        std::env::remove_var("AH_TEST_VAR_A");
        std::env::remove_var("AH_TEST_VAR_B");
    }

    #[test]
    fn test_resolve_path_missing_var() {
        std::env::remove_var("AH_TEST_NONEXISTENT_VAR");
        let result = resolve_path(r"%AH_TEST_NONEXISTENT_VAR%\subdir");
        assert!(result.is_none());
    }

    #[test]
    fn test_resolve_path_no_vars() {
        let result = resolve_path(r"C:\Windows\Installer");
        assert_eq!(result, Some(r"C:\Windows\Installer".to_string()));
    }

    #[test]
    fn test_resolve_path_malformed() {
        // Unclosed percent sign
        let result = resolve_path(r"%UNCLOSED");
        assert!(result.is_none());
    }

    #[test]
    fn test_known_caches_not_empty() {
        assert!(!KNOWN_CACHES.is_empty());
    }

    #[test]
    fn test_machine_scope_blacklist_not_empty() {
        assert!(!MACHINE_SCOPE_BLACKLIST.is_empty());
    }

    #[test]
    fn test_resolve_all_cache_paths_returns_results() {
        // On any system with USERPROFILE set, we should get at least some results
        if std::env::var("USERPROFILE").is_ok() || std::env::var("HOME").is_ok() {
            let caches = resolve_all_cache_paths();
            // We should get at least one resolved path
            // (Cargo uses CARGO_HOME or %USERPROFILE%\.cargo)
            assert!(
                !caches.is_empty(),
                "should resolve at least one cache path on a system with USERPROFILE or HOME set"
            );
        }
    }

    #[test]
    fn test_resolve_all_cache_paths_env_var_override() {
        // Set a custom CARGO_HOME and verify it's used instead of the default
        let custom_path = r"D:\custom\cargo";
        std::env::set_var("CARGO_HOME", custom_path);

        let caches = resolve_all_cache_paths();
        let cargo_entry = caches.iter().find(|c| c.name == "Cargo");
        assert!(cargo_entry.is_some(), "should find Cargo cache entry");
        assert_eq!(
            cargo_entry.map(|c| c.path.as_str()),
            Some(custom_path),
            "should use CARGO_HOME env var value"
        );

        std::env::remove_var("CARGO_HOME");
    }

    #[test]
    fn test_resolve_blacklist_paths_returns_results() {
        // The C:\Windows\Installer entry has no env vars, so it always resolves
        let paths = resolve_blacklist_paths();
        assert!(
            paths.iter().any(|p| p.contains("Installer")),
            "should resolve at least the C:\\Windows\\Installer path"
        );
    }
}
