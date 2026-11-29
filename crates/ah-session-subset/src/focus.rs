// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Path-subset session subsets: a sparse working tree of one repository of the
//! instance (`specs/Workspace-Repositories.md` § "Full workspace starting
//! points and session subsets", "Path subsets of a repository (NSP6)";
//! `specs/Named-Starting-Points.md` § "Monorepo path subsets (NSP6)").
//!
//! The repository's working tree is restricted with Git's own sparse
//! checkout in cone mode to the selected directories (the path prefixes and
//! the build inputs the materializer's `plan` reports for them), so Git's
//! index and working tree stay coherent: files outside the cone are marked
//! `skip-worktree` rather than deleted, and `git status` reports nothing
//! (<https://git-scm.com/docs/git-sparse-checkout>). Git leaves untracked
//! content (build outputs) of directories outside the cone where it is;
//! each such directory is renamed, one `rename(2)` each, into the instance's
//! **focus parking directory** `<session-root>/.ah-unfocused/<repo-id>/`,
//! which the session sandbox hides like the parking directory.
//!
//! A path subset focuses and does not isolate (Named Starting Points,
//! NSP-AREQ11): the repository's object store still holds every path, so a
//! session that needs `enforced` isolation is refused before anything is
//! prepared ([`refuse_enforced`]).

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use ah_process_output::ReliableOutput;
use serde::{Deserialize, Serialize};

use crate::SessionSubsetError;
use crate::isolation::SelectionIsolation;

/// The focus parking directory, relative to the session root.
pub const FOCUS_PARKING_DIR: &str = ".ah-unfocused";

/// The focus parking directory of the session root `root`.
pub fn focus_parking_dir(root: &Path) -> PathBuf {
    root.join(FOCUS_PARKING_DIR)
}

/// The path subset of one selected repository a session subset holds.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ViewPathFocus {
    /// The repository's id (one of the selection).
    pub repository: String,
    /// The directories its sparse working tree holds in full, relative to
    /// its root, sorted and unique: the prefixes and their build inputs.
    pub directories: Vec<String>,
}

/// A session that needs `enforced` isolation cannot be given part of a
/// repository: refused, naming the limit, before anything is prepared.
pub fn refuse_enforced(
    focus: &ViewPathFocus,
    isolation: SelectionIsolation,
) -> Result<(), SessionSubsetError> {
    if isolation == SelectionIsolation::Enforced {
        return Err(SessionSubsetError::EnforcedPathIsolation {
            repository: focus.repository.clone(),
        });
    }
    Ok(())
}

/// Check `focus`'s directories: non-empty, sorted, unique, each a relative
/// `/`-separated path with no empty, `.`, `..` or `.git` component.
pub fn check_focus(focus: &ViewPathFocus) -> Result<(), SessionSubsetError> {
    let sorted_unique = focus.directories.windows(2).all(|pair| pair[0] < pair[1]);
    let bad: Vec<&String> = focus
        .directories
        .iter()
        .filter(|dir| {
            dir.is_empty()
                || dir.starts_with('/')
                || dir.contains(['\\', '\0'])
                || dir.split('/').any(|part| matches!(part, "" | "." | ".." | ".git"))
        })
        .collect();
    if focus.directories.is_empty() || !sorted_unique || !bad.is_empty() {
        return Err(SessionSubsetError::InvalidRequest(format!(
            "the path focus on {} names directories {:?} that are not sorted, unique paths \
             inside the repository (offending: {bad:?})",
            focus.repository, focus.directories
        )));
    }
    Ok(())
}

/// The cone of `directories`: the directories held in full, and the
/// directories leading to them (the root included, as the empty path),
/// whose files Git's cone mode also checks out.
fn cone(directories: &[String]) -> (BTreeSet<PathBuf>, BTreeSet<PathBuf>) {
    let kept: BTreeSet<PathBuf> = directories.iter().map(PathBuf::from).collect();
    let mut leading = BTreeSet::from([PathBuf::new()]);
    for dir in &kept {
        let mut ancestor = dir.clone();
        while ancestor.pop() {
            leading.insert(ancestor.clone());
        }
    }
    (kept, leading)
}

/// Run `git -C dir args`; its stdout, or the failure with its stderr.
fn git(dir: &Path, args: &[&str]) -> Result<String, SessionSubsetError> {
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .reliable_output()
        .map_err(|error| {
            SessionSubsetError::io(format!("git {args:?} in {}", dir.display()), error)
        })?;
    if !output.status.success() {
        return Err(SessionSubsetError::Verification(format!(
            "git {args:?} in {} failed ({}): {}",
            dir.display(),
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        )));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// The directories below `repository` (the repository's working tree) that
/// lie outside the cone of `directories`: each a child of the root or of a
/// leading directory that is neither held nor leading, `.git` excepted.
/// Relative to the repository, sorted.
fn outside_cone(
    repository: &Path,
    directories: &[String],
) -> Result<Vec<PathBuf>, SessionSubsetError> {
    let (kept, leading) = cone(directories);
    let mut outside = Vec::new();
    for level in &leading {
        let dir = repository.join(level);
        let entries = match std::fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => {
                return Err(SessionSubsetError::io(
                    format!("list {}", dir.display()),
                    error,
                ));
            }
        };
        for entry in entries {
            let entry = entry.map_err(|error| {
                SessionSubsetError::io(format!("list {}", dir.display()), error)
            })?;
            let relative = level.join(entry.file_name());
            if level.as_os_str().is_empty() && entry.file_name() == ".git" {
                continue;
            }
            let is_dir = entry.file_type().is_ok_and(|kind| kind.is_dir());
            if is_dir && !kept.contains(&relative) && !leading.contains(&relative) {
                outside.push(relative);
            }
        }
    }
    outside.sort();
    Ok(outside)
}

/// Restrict the working tree of the repository at `repository` (in the
/// instance whose root is `root`) to `focus`: Git's cone-mode sparse
/// checkout of the focus directories, then every directory left outside the
/// cone (untracked content Git does not remove) renamed into
/// `<root>/.ah-unfocused/<repo-id>/<its path>`.
pub fn apply_focus(
    root: &Path,
    repository: &Path,
    focus: &ViewPathFocus,
) -> Result<(), SessionSubsetError> {
    check_focus(focus)?;
    let mut args = vec!["sparse-checkout", "set", "--cone", "--"];
    args.extend(focus.directories.iter().map(String::as_str));
    git(repository, &args)?;
    let parked = focus_parking_dir(root).join(&focus.repository);
    for relative in outside_cone(repository, &focus.directories)? {
        let target = parked.join(&relative);
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent).map_err(|error| {
                SessionSubsetError::io(format!("create {}", parent.display()), error)
            })?;
        }
        std::fs::rename(repository.join(&relative), &target).map_err(|error| {
            SessionSubsetError::io(
                format!("park {} of {}", relative.display(), focus.repository),
                error,
            )
        })?;
    }
    Ok(())
}

/// Check the repository at `repository` holds exactly `focus`: Git's sparse
/// checkout is the focus's cone, Git reports no change to a tracked file
/// (nothing shows as deleted), every focus directory is present and nothing
/// lies outside the cone.
pub fn verify_focus(repository: &Path, focus: &ViewPathFocus) -> Result<(), SessionSubsetError> {
    let listed: Vec<String> = git(repository, &["sparse-checkout", "list"])?
        .lines()
        .map(str::to_string)
        .collect();
    if listed != focus.directories {
        return Err(SessionSubsetError::Verification(format!(
            "the sparse checkout of {} lists {listed:?}, not {:?}",
            focus.repository, focus.directories
        )));
    }
    let status = git(
        repository,
        &["status", "--porcelain=v1", "--untracked-files=no"],
    )?;
    if !status.trim().is_empty() {
        return Err(SessionSubsetError::Verification(format!(
            "Git reports changes to tracked files of {} after restricting it to {:?}: {}",
            focus.repository,
            focus.directories,
            status.trim()
        )));
    }
    for dir in &focus.directories {
        if !repository.join(dir).is_dir() {
            return Err(SessionSubsetError::Verification(format!(
                "the focus directory {dir} of {} is missing",
                focus.repository
            )));
        }
    }
    let outside = outside_cone(repository, &focus.directories)?;
    if !outside.is_empty() {
        return Err(SessionSubsetError::Verification(format!(
            "{} still holds {outside:?} outside its focus {:?}",
            focus.repository, focus.directories
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    //! # Mocks
    //!
    //! None: a real Git repository in a temporary directory.

    use super::*;

    fn run(dir: &Path, args: &[&str]) {
        let output = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
            .args(args)
            .reliable_output()
            .unwrap();
        assert!(output.status.success(), "{args:?}: {output:?}");
    }

    fn write(path: &Path, text: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    /// A monorepo with three packages, a library and build outputs (ignored
    /// `target/` directories, an untracked file) in every package.
    fn monorepo(root: &Path) -> PathBuf {
        let repo = root.join("mono");
        std::fs::create_dir_all(&repo).unwrap();
        run(&repo, &["init", "-q"]);
        write(&repo.join("Manifest.toml"), "root\n");
        write(&repo.join(".gitignore"), "target/\n");
        write(&repo.join("libs/core/core.txt"), "core\n");
        for package in ["alpha", "beta", "gamma"] {
            write(&repo.join(format!("packages/{package}/src.txt")), package);
        }
        run(&repo, &["add", "."]);
        run(&repo, &["commit", "-q", "-m", "fixture"]);
        for package in ["alpha", "beta", "gamma"] {
            write(
                &repo.join(format!("packages/{package}/target/out.txt")),
                package,
            );
            write(
                &repo.join(format!("packages/{package}/notes.txt")),
                "untracked",
            );
        }
        repo
    }

    fn focus(directories: &[&str]) -> ViewPathFocus {
        ViewPathFocus {
            repository: "mono".into(),
            directories: directories.iter().map(|d| d.to_string()).collect(),
        }
    }

    /// The working tree holds the cone only, Git reports a clean tree, and
    /// the excluded packages' untracked outputs are parked, not deleted.
    #[test]
    fn focus_is_a_coherent_sparse_tree_with_outputs_parked() {
        let root = tempfile::tempdir().unwrap();
        let repo = monorepo(root.path());
        let focus = focus(&["libs/core", "packages/alpha"]);
        apply_focus(root.path(), &repo, &focus).expect("focus");
        verify_focus(&repo, &focus).expect("verified");
        assert!(repo.join("packages/alpha/target/out.txt").is_file());
        assert!(repo.join("packages/alpha/notes.txt").is_file());
        assert!(repo.join("libs/core/core.txt").is_file());
        assert!(
            repo.join("Manifest.toml").is_file(),
            "root files are in the cone"
        );
        for excluded in ["beta", "gamma"] {
            assert!(!repo.join("packages").join(excluded).exists(), "{excluded}");
            let parked = focus_parking_dir(root.path()).join("mono/packages").join(excluded);
            assert!(parked.join("target/out.txt").is_file(), "{excluded} parked");
        }
        // Nothing deleted or modified; the only untracked file Git reports
        // is the kept package's own (the excluded ones' were parked).
        let status = git(&repo, &["status", "--porcelain=v1"]).unwrap();
        assert_eq!(status.trim(), "?? packages/alpha/notes.txt", "Git's status");
    }

    /// The negative control of the verification: a working tree where an
    /// excluded package was deleted instead of left out of the cone shows
    /// deletions, and one that still holds an excluded directory is refused.
    #[test]
    fn verification_refuses_deletions_and_leftovers() {
        let root = tempfile::tempdir().unwrap();
        let repo = monorepo(root.path());
        let alpha = focus(&["packages/alpha"]);
        // Deleted instead of sparse: Git sees the deletions.
        std::fs::remove_dir_all(repo.join("packages/beta")).unwrap();
        run(
            &repo,
            &[
                "sparse-checkout",
                "set",
                "--cone",
                "--",
                "packages/alpha",
                "packages/beta",
            ],
        );
        let error = verify_focus(&repo, &alpha).expect_err("refused");
        assert!(error.to_string().contains("lists"), "{error}");
        let refocus = focus(&["packages/alpha", "packages/beta"]);
        let error = verify_focus(&repo, &refocus).expect_err("refused");
        assert!(error.to_string().contains("tracked files"), "{error}");

        let root = tempfile::tempdir().unwrap();
        let repo = monorepo(root.path());
        run(
            &repo,
            &["sparse-checkout", "set", "--cone", "--", "packages/alpha"],
        );
        // Git left the excluded packages' untracked outputs behind.
        let error = verify_focus(&repo, &alpha).expect_err("refused");
        assert!(error.to_string().contains("outside its focus"), "{error}");
    }

    /// A malformed focus is refused, and enforced isolation is refused,
    /// naming NSP-AREQ11.
    #[test]
    fn malformed_focus_and_enforced_isolation_are_refused() {
        for bad in [
            vec![],
            vec!["b", "a"],
            vec!["../x"],
            vec!["a/.git"],
            vec!["/a"],
        ] {
            assert!(check_focus(&focus(&bad)).is_err(), "{bad:?}");
        }
        assert!(check_focus(&focus(&["a", "b/c"])).is_ok());
        let error =
            refuse_enforced(&focus(&["a"]), SelectionIsolation::Enforced).expect_err("refused");
        assert!(error.to_string().contains("NSP-AREQ11"), "{error}");
        assert!(refuse_enforced(&focus(&["a"]), SelectionIsolation::Focus).is_ok());
    }
}
