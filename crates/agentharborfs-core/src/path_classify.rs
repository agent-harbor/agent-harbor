// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Shared path classification for FUSE/FSKit branch directory structure.
//!
//! Both FUSE and FSKit adapters expose the same virtual directory hierarchy:
//! ```text
//! /                        Root directory
//! /branches                Container for all branches
//! /branches/<16-hex>       Root of a specific branch
//! /branches/<16-hex>/...   Files within a branch
//! /.agentharborfs                Control directory
//! /.agentharborfs/control        Control file for management operations
//! ```
//!
//! This module provides the canonical implementation of path resolution
//! and inode generation so adapters stay thin wrappers.

use crate::BranchId;
use std::path::{Component, Path, PathBuf};

/// Classification of paths in the branch directory structure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResolvedPath {
    /// Root directory "/"
    Root,
    /// The /branches container directory
    BranchesContainer,
    /// Root of a specific branch: /branches/<16-hex>
    BranchRoot(BranchId),
    /// Path within a branch: /branches/<16-hex>/path/to/file
    BranchPath(BranchId, PathBuf),
    /// The /.agentharborfs control directory
    ControlDir,
    /// The /.agentharborfs/control file
    ControlFile,
    /// Path does not exist or is invalid
    NotFound,
}

/// Resolves a path to its classification in the branch directory structure.
pub fn resolve_branch_path(path: &Path) -> ResolvedPath {
    let components: Vec<_> = path.components().collect();

    // Root directory
    if components.is_empty() || (components.len() == 1 && components[0] == Component::RootDir) {
        return ResolvedPath::Root;
    }

    // Skip the root component if present
    let start = if matches!(components.first(), Some(Component::RootDir)) {
        1
    } else {
        0
    };

    if start >= components.len() {
        return ResolvedPath::Root;
    }

    let first = match components[start] {
        Component::Normal(s) => s,
        _ => return ResolvedPath::NotFound,
    };

    // Check for /branches
    if first == "branches" {
        if components.len() == start + 1 {
            return ResolvedPath::BranchesContainer;
        }

        let branch_str = match components[start + 1] {
            Component::Normal(s) => s,
            _ => return ResolvedPath::NotFound,
        };

        let branch_str = match branch_str.to_str() {
            Some(s) => s,
            None => return ResolvedPath::NotFound,
        };

        let branch_id = match branch_str.parse::<BranchId>() {
            Ok(id) => id,
            Err(_) => return ResolvedPath::NotFound,
        };

        if components.len() == start + 2 {
            return ResolvedPath::BranchRoot(branch_id);
        }

        // Build path within branch from remaining components
        let mut branch_path = PathBuf::new();
        branch_path.push("/");
        for component in &components[(start + 2)..] {
            if let Component::Normal(s) = component {
                branch_path.push(s);
            } else {
                return ResolvedPath::NotFound;
            }
        }

        return ResolvedPath::BranchPath(branch_id, branch_path);
    }

    // Check for /.agentharborfs
    if first == ".agentharborfs" {
        if components.len() == start + 1 {
            return ResolvedPath::ControlDir;
        }

        let second = match components[start + 1] {
            Component::Normal(s) => s,
            _ => return ResolvedPath::NotFound,
        };

        if second == "control" && components.len() == start + 2 {
            return ResolvedPath::ControlFile;
        }

        return ResolvedPath::NotFound;
    }

    ResolvedPath::NotFound
}

/// Generates a unique inode number for a node within a branch.
///
/// Algorithm: `(branch_id.0.rotate_left(32)) ^ path_hash ^ node_id`
///
/// Including `node_id` is required for POSIX rename(2) semantics:
/// when `rename(src, dst)` succeeds, the kernel's `d_move` keeps the
/// source's inode bound to the destination's dentry.  If two different
/// nodes ever shared the same inode (e.g. a freshly-`create`-d file at
/// `src` after `rename(src, dst)`), the adapter's `inode -> path` map
/// would collapse — kernel reads of `dst` (still bound to the moved
/// inode) would race against the new `src`'s content.  That race
/// surfaced as flaky `E0463: can't find crate` and zero-length-file
/// reads on the AgentHarborFS-FUSE cargo bench.
///
/// Mixing `path_hash` in *addition* to `node_id` keeps the original
/// branch-cache-isolation property (different branches with the same
/// node still get different inodes via `branch_id`).
#[cfg(unix)]
pub fn generate_inode(branch_id: BranchId, path: &Path, node_id: u64) -> u64 {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};
    use std::os::unix::ffi::OsStrExt;

    let mut hasher = DefaultHasher::new();
    path.as_os_str().as_bytes().hash(&mut hasher);
    let path_hash = hasher.finish();

    branch_id.0.rotate_left(32) ^ path_hash ^ node_id
}

/// Non-Unix counterpart of [`generate_inode`].
///
/// `OsStr` exposes no guaranteed byte view on Windows, so the path bytes come
/// from the lossy transcoding instead. The algorithm — and therefore the
/// uniqueness reasoning documented above — is identical; only the byte source
/// differs, and generated inodes are never persisted nor compared across hosts.
///
/// This exists so callers in cross-platform crates (notably `agentharborfs-ffi`, which
/// builds for Windows too) can share one identity generator instead of forking
/// the algorithm per platform.
#[cfg(not(unix))]
pub fn generate_inode(branch_id: BranchId, path: &Path, node_id: u64) -> u64 {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};

    let mut hasher = DefaultHasher::new();
    path.to_string_lossy().as_bytes().hash(&mut hasher);
    let path_hash = hasher.finish();

    branch_id.0.rotate_left(32) ^ path_hash ^ node_id
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_resolve_root() {
        assert_eq!(resolve_branch_path(Path::new("/")), ResolvedPath::Root);
    }

    #[test]
    fn test_resolve_branches_container() {
        assert_eq!(
            resolve_branch_path(Path::new("/branches")),
            ResolvedPath::BranchesContainer
        );
    }

    #[test]
    fn test_resolve_control() {
        assert_eq!(
            resolve_branch_path(Path::new("/.agentharborfs")),
            ResolvedPath::ControlDir
        );
        assert_eq!(
            resolve_branch_path(Path::new("/.agentharborfs/control")),
            ResolvedPath::ControlFile
        );
    }

    #[test]
    fn test_resolve_not_found() {
        assert_eq!(
            resolve_branch_path(Path::new("/unknown")),
            ResolvedPath::NotFound
        );
    }
}
