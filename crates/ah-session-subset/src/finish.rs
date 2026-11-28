// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Finishing a session subset inside its branch (WA3b).
//!
//! `specs/Workspace-Repositories.md` § "Preparing a session subset", step 2:
//! every step that reads or writes the instance runs **inside the branch**,
//! through `ah branch exec`, so it sees the branch where every command
//! launched in it does. Under AgentHarborFS interpose the branch is visible
//! only to processes bound to it; on Linux ZFS and Btrfs `ah branch exec`
//! shows it at the source path. So parking (step 3), the path focus (NSP6),
//! the cache delivery of a named starting point and verification (step 5)
//! are one plan ([`FinishSubsetPlan`]) that the hidden helper
//! `ah agent workspace finish-subset --plan <file>` carries out with
//! [`finish_subset`] where `ah branch exec` started it, reporting where the
//! instance was for it (`AH_BRANCH_PATH`) and what it parked
//! ([`FinishSubsetReport`]).

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use ah_execution_profiles::session_policy::{park_repository_at, parked_repositories};
use ah_process_output::ReliableOutput;
use serde::{Deserialize, Serialize};

use crate::SessionSubsetError;
use crate::focus::{ViewPathFocus, apply_focus, verify_focus};
use crate::view::SubsetRepository;

/// The variable `ah branch exec` sets to the branch's path for `CMD`
/// (`specs/CLI/snapshot.md`, the branch context).
pub const ENV_BRANCH_PATH: &str = "AH_BRANCH_PATH";

/// A named starting point's cache artifact, imported into the instance's
/// cache store (`specs/Named-Starting-Points.md`, the session's cache).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CacheDelivery {
    /// The cache store's directory, relative to the instance root
    /// (`.ah-cache`).
    pub dir: String,
    /// The shipped cache backend's mode the store is opened with.
    pub mode: String,
    /// The exported bundle, on the host.
    pub bundle: PathBuf,
    /// The bundle's digest, as the export reported it.
    pub digest: String,
    /// The one artifact identity the import must yield.
    pub identity: String,
}

/// What the helper does inside the instance.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FinishSubsetPlan {
    /// The repositories the session sees: each must be at its path and
    /// commit.
    pub selected: Vec<SubsetRepository>,
    /// The repositories outside the selection: each must be absent from its
    /// path afterwards.
    pub excluded: Vec<SubsetRepository>,
    /// Whether the excluded repositories are present and are parked (a
    /// branch of the full baseline), or were never materialized (the
    /// fallback).
    pub park: bool,
    /// The path focus of one selected repository, with its path.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub focus: Option<(ViewPathFocus, String)>,
    /// The cache artifact to deliver, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache: Option<CacheDelivery>,
}

/// What the helper reports, as JSON on its standard output.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FinishSubsetReport {
    /// Where the instance was for the helper (`AH_BRANCH_PATH`, or the
    /// directory of the fallback).
    pub branch_path: PathBuf,
    /// The repositories it parked, sorted.
    pub parked: Vec<String>,
    /// How long parking took, in milliseconds (the session reports it).
    pub parking_ms: u64,
}

impl FinishSubsetPlan {
    /// Read a plan file.
    pub fn read(path: &Path) -> Result<Self, SessionSubsetError> {
        let bytes = std::fs::read(path)
            .map_err(|error| SessionSubsetError::io(format!("read {}", path.display()), error))?;
        serde_json::from_slice(&bytes)
            .map_err(|error| SessionSubsetError::io(format!("parse {}", path.display()), error))
    }
}

/// Carry out `plan` in the instance at `root`: park every excluded
/// repository (one `rename(2)` each), apply the path focus, deliver the
/// cache through `deliver` (given the cache directory and the delivery), and
/// verify the layout: each selected repository at its path and commit, each
/// excluded one absent from its path and parked exactly when `plan.park`,
/// and the focus as Git reports it.
pub fn finish_subset(
    root: &Path,
    plan: &FinishSubsetPlan,
    deliver: impl FnOnce(&Path, &CacheDelivery) -> Result<(), String>,
) -> Result<FinishSubsetReport, SessionSubsetError> {
    let started = std::time::Instant::now();
    if plan.park {
        for repo in &plan.excluded {
            park_repository_at(root, &repo.id, Path::new(&repo.path))
                .map_err(|error| SessionSubsetError::io(format!("park {}", repo.id), error))?;
        }
    }
    let parking_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    if let Some((focus, path)) = &plan.focus {
        apply_focus(root, &root.join(path), focus)?;
    }
    if let Some(cache) = &plan.cache {
        let dir = root.join(&cache.dir);
        if !is_one_relative_component(&cache.dir) {
            return Err(SessionSubsetError::InvalidRequest(format!(
                "the cache directory {:?} is not one component of the instance",
                cache.dir
            )));
        }
        deliver(&dir, cache).map_err(|error| {
            SessionSubsetError::io(format!("deliver the cache into {}", dir.display()), error)
        })?;
    }
    let selected: Vec<&SubsetRepository> = plan.selected.iter().collect();
    let excluded: Vec<&SubsetRepository> = plan.excluded.iter().collect();
    verify_layout(root, &selected, &excluded, plan.park)?;
    if let Some((focus, path)) = &plan.focus {
        verify_focus(&root.join(path), focus)?;
    }
    let parked: BTreeSet<String> = if plan.park {
        plan.excluded.iter().map(|repo| repo.id.clone()).collect()
    } else {
        BTreeSet::new()
    };
    Ok(FinishSubsetReport {
        branch_path: root.to_path_buf(),
        parked: parked.into_iter().collect(),
        parking_ms,
    })
}

fn is_one_relative_component(dir: &str) -> bool {
    let mut components = Path::new(dir).components();
    matches!(components.next(), Some(std::path::Component::Normal(_)))
        && components.next().is_none()
}

/// Check the instance has the promised layout: each selected repository at
/// its path and commit, each excluded one absent from its path and parked
/// exactly when `should_be_parked`.
pub(crate) fn verify_layout(
    root: &Path,
    selected: &[&SubsetRepository],
    excluded: &[&SubsetRepository],
    should_be_parked: bool,
) -> Result<(), SessionSubsetError> {
    verify_heads(root, selected.iter().copied())?;
    let parked =
        parked_repositories(root).map_err(|error| SessionSubsetError::io("list parked", error))?;
    for repo in excluded {
        if std::fs::symlink_metadata(root.join(&repo.path)).is_ok() {
            return Err(SessionSubsetError::Verification(format!(
                "excluded repository {} is still at {}",
                repo.id, repo.path
            )));
        }
        if should_be_parked != parked.contains(&repo.id) {
            return Err(SessionSubsetError::Verification(format!(
                "excluded repository {} is {}parked",
                repo.id,
                if should_be_parked { "not " } else { "" }
            )));
        }
    }
    Ok(())
}

/// Each repository is at its path and its `HEAD` is its commit.
pub(crate) fn verify_heads<'a>(
    root: &Path,
    repositories: impl Iterator<Item = &'a SubsetRepository>,
) -> Result<(), SessionSubsetError> {
    for repo in repositories {
        let dir = root.join(&repo.path);
        let output = std::process::Command::new("git")
            .arg("-C")
            .arg(&dir)
            .args(["rev-parse", "HEAD"])
            .reliable_output()
            .map_err(|error| {
                SessionSubsetError::io(format!("git rev-parse in {}", dir.display()), error)
            })?;
        let head = String::from_utf8_lossy(&output.stdout).trim().to_string();
        if !output.status.success() || head != repo.commit {
            return Err(SessionSubsetError::Verification(format!(
                "repository {} at {} is at {:?}, not {}: {}",
                repo.id,
                repo.path,
                head,
                repo.commit,
                String::from_utf8_lossy(&output.stderr).trim()
            )));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_cache_directory_is_one_component_of_the_instance() {
        assert!(is_one_relative_component(".ah-cache"));
        for bad in ["", "..", "/abs", "a/b", "."] {
            assert!(!is_one_relative_component(bad), "{bad:?}");
        }
    }
}
