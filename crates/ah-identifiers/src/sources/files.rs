// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The file-index source: the workspace's files.
//!
//! `specs/Clickable-Identifiers.md` § "Registry sources": the initial load is
//! a walk of the workspace honoring VCS ignore rules; the index is kept current
//! by the recorder's filesystem change events for the workspace, and a
//! full-path citation that misses is checked with one `stat` before it is
//! declared inert (both done by the annotation stage, which owns those
//! events and citations).

use std::path::{Path, PathBuf};

use super::SourceUpdate;

/// Directory names never indexed even where no ignore file excludes them: the
/// build and dependency trees of the toolchains this repository's agents work
/// with. Version-control metadata and other dot-directories are excluded as
/// hidden entries.
const ALWAYS_SKIPPED_DIRS: &[&str] = &["target", "node_modules"];

/// The workspace files under `root`, as workspace-relative `/`-separated
/// paths, sorted.
///
/// Honors `.gitignore`, `.ignore`, `.git/info/exclude` and the global git
/// excludes (through the `ignore` crate, the walker ripgrep uses:
/// <https://docs.rs/ignore/latest/ignore/struct.WalkBuilder.html>), also in a
/// workspace that is not a git checkout; skips hidden entries and
/// [`ALWAYS_SKIPPED_DIRS`]. Symbolic links are not followed, so the walk stays
/// inside the workspace. Entries the walk cannot read are skipped: a file the
/// index misses is still found by the stage's `stat` of a full-path citation.
pub fn walk_workspace(root: &Path) -> std::io::Result<Vec<String>> {
    let metadata = std::fs::metadata(root)?;
    if !metadata.is_dir() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::NotADirectory,
            format!("workspace root {} is not a directory", root.display()),
        ));
    }
    let mut paths = Vec::new();
    let walker = ignore::WalkBuilder::new(root)
        .hidden(true)
        .git_ignore(true)
        .git_exclude(true)
        .git_global(true)
        .require_git(false)
        .follow_links(false)
        .filter_entry(|entry| {
            !(entry.file_type().is_some_and(|t| t.is_dir())
                && ALWAYS_SKIPPED_DIRS.iter().any(|name| entry.file_name() == *name))
        })
        .build();
    for entry in walker.flatten() {
        if !entry.file_type().is_some_and(|t| t.is_file()) {
            continue;
        }
        if let Some(rel) = relative_path(root, entry.path()) {
            paths.push(rel);
        }
    }
    paths.sort_unstable();
    Ok(paths)
}

/// The initial load of the file-index source: one [`SourceUpdate::AddFile`]
/// per workspace file.
pub fn initial_load(root: &Path) -> std::io::Result<Vec<SourceUpdate>> {
    Ok(walk_workspace(root)?.into_iter().map(SourceUpdate::AddFile).collect())
}

/// The update for a workspace file the recorder saw change: added when it is
/// a regular file now, removed otherwise.
pub fn update_for_changed_file(root: &Path, rel: &str) -> SourceUpdate {
    if root.join(rel).is_file() {
        SourceUpdate::AddFile(rel.to_string())
    } else {
        SourceUpdate::RemoveFile(rel.to_string())
    }
}

/// `path` relative to `root`, `/`-separated, when it lies under it and is
/// valid UTF-8.
pub fn relative_path(root: &Path, path: &Path) -> Option<String> {
    let rel: PathBuf = path.strip_prefix(root).ok()?.to_path_buf();
    let mut out = String::new();
    for component in rel.components() {
        let std::path::Component::Normal(name) = component else {
            return None;
        };
        if !out.is_empty() {
            out.push('/');
        }
        out.push_str(name.to_str()?);
    }
    (!out.is_empty()).then_some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn walk_honors_ignore_rules_hidden_entries_and_build_dirs() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        for path in [
            "src/lib.rs",
            "README.md",
            "target/debug/build.rs",
            "web/node_modules/x/index.js",
            ".git/config",
            ".hidden/notes.md",
            "generated/out.rs",
            "keep/kept.rs",
        ] {
            let full = root.join(path);
            std::fs::create_dir_all(full.parent().unwrap()).unwrap();
            std::fs::write(&full, b"x").unwrap();
        }
        std::fs::write(root.join(".gitignore"), b"generated/\n").unwrap();
        assert_eq!(
            walk_workspace(root).unwrap(),
            vec!["README.md", "keep/kept.rs", "src/lib.rs"]
        );
    }

    #[test]
    fn a_missing_root_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        assert!(walk_workspace(&dir.path().join("absent")).is_err());
    }
}
