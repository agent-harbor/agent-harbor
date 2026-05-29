// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Safety validation for test filesystem paths.
//!
//! This module ensures that the loop driver only operates on designated test
//! filesystems to prevent accidental modification of production code or data.

use anyhow::{Context, Result, bail};
use std::path::{Path, PathBuf};

/// Validates that the workspace is in an allowed test filesystem location.
///
/// This is a critical safety guard to prevent the loop driver from operating
/// on production code or user data. Only paths starting with specific test
/// prefixes are allowed.
///
/// # Allowed Prefixes
///
/// - `/AH_test_zfs/` - ZFS test dataset (created via `just create-test-filesystems`)
/// - `/tmp/` - System temporary directory
/// - `$TMPDIR/` - User's temporary directory (if set)
/// - `{project_root}/test-runs/` - Project-local test runs directory
///
/// # Arguments
///
/// * `workspace` - The workspace path to validate
///
/// # Errors
///
/// Returns an error if the workspace is not in an allowed test filesystem.
///
/// # Examples
///
/// ```rust,ignore
/// use std::path::Path;
/// use loop_driver_poc::safety::validate_test_filesystem_path;
///
/// // Valid test paths
/// assert!(validate_test_filesystem_path(Path::new("/AH_test_zfs/my-workspace")).is_ok());
/// assert!(validate_test_filesystem_path(Path::new("/tmp/test-workspace")).is_ok());
///
/// // Invalid paths
/// assert!(validate_test_filesystem_path(Path::new("/home/user/project")).is_err());
/// assert!(validate_test_filesystem_path(Path::new("/var/www")).is_err());
/// ```
pub fn validate_test_filesystem_path(workspace: &Path) -> Result<()> {
    // Build list of allowed prefixes
    let mut allowed_prefixes = vec![PathBuf::from("/AH_test_zfs"), PathBuf::from("/tmp")];

    // Add platform temp locations. On Windows, `tempfile` follows
    // `TEMP`/`TMP`/`std::env::temp_dir()`, while MSYS-based test wrappers
    // commonly set `TMPDIR` to a Unix-style path. Accept all of them so the
    // safety guard matches the standard temp-directory resolver.
    allowed_prefixes.push(std::env::temp_dir());
    for key in ["TMPDIR", "TEMP", "TMP"] {
        if let Ok(value) = std::env::var(key) {
            if !value.is_empty() {
                let prefix = PathBuf::from(value);
                if !allowed_prefixes.contains(&prefix) {
                    allowed_prefixes.push(prefix);
                }
            }
        }
    }

    // Add project_root/test-runs/ if we can determine project root
    // The project root is the directory containing Cargo.toml with workspace
    if let Ok(current_exe) = std::env::current_exe() {
        // Walk up from the executable to find the workspace root
        // In development: target/debug/loop-driver-poc
        // In release: target/release/loop-driver-poc
        if let Some(mut ancestor) = current_exe.parent() {
            // Walk up to find workspace root (contains Cargo.toml with [workspace])
            while let Some(parent) = ancestor.parent() {
                let cargo_toml = parent.join("Cargo.toml");
                if cargo_toml.exists() {
                    // Check if this is the workspace root by looking for [workspace]
                    if let Ok(content) = std::fs::read_to_string(&cargo_toml) {
                        if content.contains("[workspace]") {
                            allowed_prefixes.push(parent.join("test-runs"));
                            break;
                        }
                    }
                }
                ancestor = parent;
            }
        }
    }

    // Also check from current working directory
    if let Ok(cwd) = std::env::current_dir() {
        let mut ancestor = cwd.as_path();
        while let Some(parent) = ancestor.parent() {
            let cargo_toml = parent.join("Cargo.toml");
            if cargo_toml.exists() {
                if let Ok(content) = std::fs::read_to_string(&cargo_toml) {
                    if content.contains("[workspace]") {
                        let test_runs = parent.join("test-runs");
                        if !allowed_prefixes.contains(&test_runs) {
                            allowed_prefixes.push(test_runs);
                        }
                        break;
                    }
                }
            }
            ancestor = parent;
        }
    }

    // Canonicalize the workspace path (resolve symlinks, relative paths)
    let canonical_workspace = workspace.canonicalize().context(format!(
        "Failed to canonicalize workspace path '{}'",
        workspace.display()
    ))?;

    // Check if the canonical path starts with any allowed prefix
    for prefix in &allowed_prefixes {
        if !prefix.as_os_str().is_empty() {
            // Canonicalize the prefix if it exists
            if let Ok(canonical_prefix) = prefix.canonicalize() {
                if canonical_workspace.starts_with(&canonical_prefix) {
                    tracing::info!(
                        workspace = %canonical_workspace.display(),
                        prefix = %canonical_prefix.display(),
                        "Workspace validated against test filesystem"
                    );
                    return Ok(());
                }
            } else {
                // Prefix doesn't exist yet - check against non-canonical path
                // This handles the case where test-runs/ hasn't been created yet
                if canonical_workspace.starts_with(prefix) {
                    tracing::info!(
                        workspace = %canonical_workspace.display(),
                        prefix = %prefix.display(),
                        "Workspace validated against test filesystem (prefix not yet created)"
                    );
                    return Ok(());
                }
            }
        }
    }

    bail!(
        "SAFETY: Workspace '{}' is not in an allowed test filesystem.\n\
         Allowed prefixes: {:?}\n\
         This is a safety guard to prevent accidental modification of production code.",
        workspace.display(),
        allowed_prefixes.iter().map(|p| p.display().to_string()).collect::<Vec<_>>()
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    /// Verifies temporary directory paths are accepted as valid test paths.
    #[test]
    fn test_tmp_path_allowed() {
        let tmp = TempDir::new().unwrap();
        assert!(validate_test_filesystem_path(tmp.path()).is_ok());
    }

    /// Ensures home directory paths are rejected for safety.
    #[test]
    fn test_home_path_rejected() {
        let home = std::env::var("HOME").unwrap_or_else(|_| "/home/user".to_string());
        let home_path = PathBuf::from(home);
        assert!(validate_test_filesystem_path(&home_path).is_err());
    }

    /// Ensures root filesystem path is rejected for safety.
    #[test]
    fn test_root_path_rejected() {
        assert!(validate_test_filesystem_path(Path::new("/")).is_err());
    }

    /// Ensures /var system path is rejected for safety.
    #[test]
    fn test_var_path_rejected() {
        assert!(validate_test_filesystem_path(Path::new("/var")).is_err());
    }

    /// Ensures /usr system path is rejected for safety.
    #[test]
    fn test_usr_path_rejected() {
        assert!(validate_test_filesystem_path(Path::new("/usr")).is_err());
    }
}
