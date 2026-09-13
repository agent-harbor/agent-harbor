// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Workspace-root detection for AgentHarborFS standalone hosts.
//!
//! Spec: `specs/Public/Glossary.md` § "Workspace" — *"A directory containing
//! one or more VCS repositories that are managed together. Auto-detected by
//! walking up from the current directory to find the top-most directory that
//! directly contains VCS-root subdirectories. Can be explicitly marked with
//! a `.ah-workspace` file."*
//!
//! ## Why a duplicate of `ah-core::workspace`?
//!
//! `ah-core` sits *above* `agentharborfs-core` in the dep graph, so we can't
//! reach for its richer detector here.  The agentharborfs hosts
//! (`agentharborfs-winfsp-host`, `agentharborfs-fuse-host`, `agentharborfs-fuse`,
//! `agentharborfs-daemon`) need workspace detection in order to compute a
//! sensible default backstore root when no `--workspace-root` /
//! `--backstore-root` flag is supplied.  Rather than carve a new tiny
//! shared crate, this module is a deliberately minimal copy of the
//! detection algorithm — just enough for the host binaries to find a
//! reasonable place to put `.ah/backstore`.  The authoritative detector
//! used by the `ah` CLI lives in `crates/ah-core/src/workspace.rs` and
//! returns richer metadata (detection method, parsed `.ah-workspace`
//! config, stable ID); both implementations agree on the precedence
//! rules below.
//!
//! ## Precedence (highest first)
//!
//! 1. `.ah-workspace` marker on an ancestor (explicit workspace).
//! 2. Nearest ancestor (above CWD) that directly contains **two or
//!    more** VCS-root subdirectories — a true multi-repo workspace.
//!    The "≥ 2" requirement and the system-root stop list together
//!    prevent false positives from temp-dir noise (e.g. `/tmp` may
//!    contain unrelated `.git` dirs from concurrent test runs).
//! 3. Nearest ancestor that *is* a VCS root (single-repo case).
//! 4. CWD itself, as a last-resort fallback so the hosts never
//!    return `None` when launched outside any VCS scope.

use std::path::{Path, PathBuf};

const VCS_MARKERS: &[&str] = &[".git", ".hg", ".bzr", ".fossil", ".jj", ".svn"];

/// Detect the workspace root for the given `cwd`.  Always returns
/// `Some` (falls back to `cwd` itself if no marker / VCS root is found).
pub fn detect_workspace_root(cwd: &Path) -> Option<PathBuf> {
    let cwd = std::fs::canonicalize(cwd).unwrap_or_else(|_| cwd.to_path_buf());

    if let Some(p) = find_ancestor_with(&cwd, ".ah-workspace") {
        return Some(p);
    }
    if let Some(p) = find_multi_repo_parent(&cwd) {
        return Some(p);
    }
    if let Some(p) = find_single_vcs_root(&cwd) {
        return Some(p);
    }
    Some(cwd)
}

fn find_ancestor_with(start: &Path, marker: &str) -> Option<PathBuf> {
    for dir in start.ancestors() {
        if dir.join(marker).exists() {
            return Some(dir.to_path_buf());
        }
    }
    None
}

/// Walk up from `start.parent()`, returning the nearest ancestor that
/// directly contains ≥ 2 VCS-root subdirectories.  Stops at system
/// roots to avoid being fooled by unrelated repos in `/tmp` etc.
fn find_multi_repo_parent(start: &Path) -> Option<PathBuf> {
    let mut current = start.parent().map(|p| p.to_path_buf());
    while let Some(dir) = current {
        if is_system_root_or_child(&dir) {
            break;
        }
        if count_vcs_root_children(&dir) >= 2 {
            return Some(dir);
        }
        current = dir.parent().map(|p| p.to_path_buf());
    }
    None
}

fn find_single_vcs_root(start: &Path) -> Option<PathBuf> {
    for dir in start.ancestors() {
        if is_vcs_root(dir) {
            return Some(dir.to_path_buf());
        }
    }
    None
}

fn is_vcs_root(dir: &Path) -> bool {
    VCS_MARKERS.iter().any(|m| dir.join(m).exists())
}

fn count_vcs_root_children(dir: &Path) -> usize {
    let entries = match std::fs::read_dir(dir) {
        Ok(e) => e,
        Err(_) => return 0,
    };
    let mut count = 0;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() && is_vcs_root(&path) {
            count += 1;
            if count >= 2 {
                return count;
            }
        }
    }
    count
}

/// Returns true if `dir` is the filesystem root, a direct child of
/// root (e.g. `/tmp`, `/home`, `C:\`), or the OS temp directory.
/// These never qualify as a workspace.
fn is_system_root_or_child(dir: &Path) -> bool {
    match dir.parent() {
        None => return true,
        Some(parent) if parent.parent().is_none() => return true,
        _ => {}
    }
    if let Ok(tmp) = std::env::temp_dir().canonicalize() {
        if let Ok(canonical) = dir.canonicalize() {
            if canonical == tmp {
                return true;
            }
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn explicit_marker_wins() {
        let tmp = tempfile::tempdir().unwrap();
        let ws = tmp.path();
        let inner = ws.join("repo-a").join("src");
        fs::create_dir_all(&inner).unwrap();
        fs::create_dir_all(ws.join("repo-a").join(".git")).unwrap();
        fs::write(ws.join(".ah-workspace"), b"").unwrap();

        let detected = detect_workspace_root(&inner).unwrap();
        assert_eq!(detected, fs::canonicalize(ws).unwrap());
    }

    #[test]
    fn multi_repo_parent_detected() {
        let tmp = tempfile::tempdir().unwrap();
        let ws = tmp.path().join("ws");
        fs::create_dir_all(ws.join("repo-a").join(".git")).unwrap();
        fs::create_dir_all(ws.join("repo-b").join(".git")).unwrap();
        let cwd = ws.join("repo-a").join("src");
        fs::create_dir_all(&cwd).unwrap();

        let detected = detect_workspace_root(&cwd).unwrap();
        assert_eq!(detected, fs::canonicalize(&ws).unwrap());
    }

    #[test]
    fn single_repo_returns_repo_root() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("only-repo");
        let inner = repo.join("src");
        fs::create_dir_all(&inner).unwrap();
        fs::create_dir_all(repo.join(".git")).unwrap();

        // Only one VCS root (`repo`); multi-repo detector returns None,
        // single-repo fallback returns `repo`.
        let detected = detect_workspace_root(&inner).unwrap();
        assert_eq!(detected, fs::canonicalize(&repo).unwrap());
    }

    // Note: there is no "no VCS in subtree, expect CWD fallback" test
    // here.  In a real dev environment the user's home directory
    // typically contains multiple sibling git repos, which makes the
    // detector legitimately match `~` as a multi-repo workspace —
    // behavior that matches `ah-core::workspace::detect_workspace`.
    // Asserting on the CWD-fallback path therefore can't be done
    // reliably from a temp directory whose ancestors we don't control.
}
