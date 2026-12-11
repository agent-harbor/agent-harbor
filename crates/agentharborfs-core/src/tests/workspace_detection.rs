// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Which directory `workspace::detect_workspace_root` calls a workspace
//! (`specs/Glossary.md` § "Workspace"): the walk that looks for a
//! multi-repo workspace stops at the OS temp directory, so repositories
//! other runs left there make nothing a workspace.

use crate::workspace::detect_workspace_root;
use std::fs;
use std::path::Path;

/// `dir` as `detect_workspace_root` reports it.
fn canonical(dir: &Path) -> std::path::PathBuf {
    fs::canonicalize(dir).expect("canonicalize")
}

/// A temp directory whose `.git` makes it a VCS root.
fn repository_in_temp_dir() -> tempfile::TempDir {
    let repo = tempfile::tempdir().expect("temp dir");
    fs::create_dir(repo.path().join(".git")).expect("mkdir .git");
    repo
}

/// The multi-repo walk stops at the OS temp directory ("the system-root
/// stop list ... prevent[s] false positives from temp-dir noise (e.g.
/// `/tmp` may contain unrelated `.git` dirs from concurrent test runs)"):
/// a repository made in the temp directory, next to two others left there,
/// is still a single-repo workspace of its own.
///
/// Kills `workspace.rs: replace is_system_root_or_child -> bool with false`.
#[test]
fn repositories_left_in_the_temp_dir_do_not_make_it_a_workspace() {
    let _noise = [repository_in_temp_dir(), repository_in_temp_dir()];
    let tmp = tempfile::tempdir().expect("temp dir");
    let repo = tmp.path().join("repo");
    fs::create_dir_all(repo.join(".git")).expect("repo/.git");
    fs::create_dir_all(repo.join("src")).expect("repo/src");

    assert_eq!(
        detect_workspace_root(&repo.join("src")),
        Some(canonical(&repo)),
        "repositories in {} must not turn the temp directory into a workspace",
        std::env::temp_dir().display()
    );
}
