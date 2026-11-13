// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Checking a materialization against its authorized plan.
//!
//! "Final materialization must match the authorized plan"
//! (`specs/Workspace-Repositories.md` §"Project materializer protocol"). Two
//! checks, both by the preparer, both before anything is published:
//!
//! - [`compare_result`] — what the materializer *reports* (repositories,
//!   paths, commits, dependency links, evidence) is exactly the plan;
//! - [`inspect_layout`] — what is *on disk* in the staging directory is exactly
//!   that: every planned repository is a real directory (no symlink on the
//!   way) that is the top level of its own Git repository, its `HEAD` is the
//!   planned commit and its tree is the reported one, and nothing else exists
//!   outside the repositories.
//!
//! The materializer's report is never trusted on its own: a materializer that
//! claims the planned commits but checked out others fails the second check.

use crate::protocol::{EVIDENCE_GIT_HEAD, MaterializeResult, Plan};
use crate::validate::classify_path;
use ah_process_output::ReliableOutput;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

/// Every difference between `result` and `plan`; empty when they match.
pub fn compare_result(plan: &Plan, result: &MaterializeResult) -> Vec<String> {
    let mut mismatches = Vec::new();
    let planned: BTreeMap<&str, (&str, &str)> = plan
        .repositories
        .iter()
        .map(|repo| (repo.id.as_str(), (repo.path.as_str(), repo.commit.as_str())))
        .collect();
    let mut reported = BTreeMap::new();
    for repo in &result.repositories {
        if reported
            .insert(repo.id.as_str(), (repo.path.as_str(), repo.commit.as_str()))
            .is_some()
        {
            mismatches.push(format!("repository {} is reported more than once", repo.id));
        }
    }
    for (id, (path, commit)) in &planned {
        match reported.get(id) {
            None => mismatches.push(format!("planned repository {id} was not materialized")),
            Some((actual_path, actual_commit)) => {
                if actual_path != path {
                    mismatches.push(format!(
                        "repository {id} is at {actual_path}, the plan puts it at {path}"
                    ));
                }
                if actual_commit != commit {
                    mismatches.push(format!(
                        "repository {id} is at commit {actual_commit}, the plan pins {commit}"
                    ));
                }
            }
        }
    }
    for id in reported.keys() {
        if !planned.contains_key(id) {
            mismatches.push(format!(
                "repository {id} was materialized but is not in the plan"
            ));
        }
    }

    let planned_links: BTreeSet<(&str, &str)> = plan
        .repositories
        .iter()
        .flat_map(|repo| repo.depends_on.iter().map(move |dep| (repo.id.as_str(), dep.as_str())))
        .collect();
    let reported_links: BTreeSet<(&str, &str)> = result
        .dependency_links
        .iter()
        .map(|link| (link.from.as_str(), link.to.as_str()))
        .collect();
    for (from, to) in planned_links.difference(&reported_links) {
        mismatches.push(format!(
            "the dependency link {from} -> {to} of the plan is missing"
        ));
    }
    for (from, to) in reported_links.difference(&planned_links) {
        mismatches.push(format!(
            "the dependency link {from} -> {to} is not in the plan"
        ));
    }

    let mut evidenced = BTreeSet::new();
    for evidence in &result.evidence {
        if evidence.kind != EVIDENCE_GIT_HEAD {
            mismatches.push(format!(
                "evidence of kind {} for {} is not defined by protocol version 1",
                evidence.kind, evidence.repository
            ));
            continue;
        }
        match planned.get(evidence.repository.as_str()) {
            None => mismatches.push(format!(
                "evidence names repository {}, which is not in the plan",
                evidence.repository
            )),
            Some((_, commit)) if evidence.head != *commit => mismatches.push(format!(
                "evidence for {} shows HEAD {}, the plan pins {commit}",
                evidence.repository, evidence.head
            )),
            Some(_) => {
                evidenced.insert(evidence.repository.as_str());
            }
        }
    }
    for id in planned.keys() {
        if !evidenced.contains(id) {
            mismatches.push(format!("no evidence for repository {id}"));
        }
    }
    mismatches
}

/// Every difference between the directory `root` and the plan (with the
/// trees the result reports); empty when they match.
pub fn inspect_layout(root: &Path, plan: &Plan, result: &MaterializeResult) -> Vec<String> {
    let mut mismatches = Vec::new();
    let trees: BTreeMap<&str, &str> = result
        .evidence
        .iter()
        .map(|evidence| (evidence.repository.as_str(), evidence.tree.as_str()))
        .collect();
    let mut roots: BTreeSet<Vec<String>> = BTreeSet::new();
    for repo in &plan.repositories {
        let components = match classify_path(&repo.path) {
            Ok(components) => components,
            Err((class, why)) => {
                mismatches.push(format!(
                    "planned path {} is refused ({class}: {why})",
                    repo.path
                ));
                continue;
            }
        };
        let mut dir = root.to_path_buf();
        let mut symlinked = false;
        for component in &components {
            dir.push(component);
            if std::fs::symlink_metadata(&dir).is_ok_and(|meta| meta.file_type().is_symlink()) {
                mismatches.push(format!(
                    "{} (towards {}) is a symbolic link",
                    dir.display(),
                    repo.id
                ));
                symlinked = true;
                break;
            }
        }
        roots.insert(components);
        if symlinked {
            continue;
        }
        if !dir.is_dir() {
            mismatches.push(format!(
                "repository {} is missing at {}",
                repo.id, repo.path
            ));
            continue;
        }
        match git_head(&dir) {
            Err(error) => {
                mismatches.push(format!("repository {} at {}: {error}", repo.id, repo.path))
            }
            Ok(head) => {
                let canonical = dunce::canonicalize(&dir).unwrap_or(dir.clone());
                if head.toplevel != canonical {
                    mismatches.push(format!(
                        "{} is not the top level of its own repository (Git reports {})",
                        repo.path,
                        head.toplevel.display()
                    ));
                }
                if head.commit != repo.commit {
                    mismatches.push(format!(
                        "repository {} has HEAD {} on disk, the plan pins {}",
                        repo.id, head.commit, repo.commit
                    ));
                }
                match trees.get(repo.id.as_str()) {
                    Some(tree) if *tree != head.tree => mismatches.push(format!(
                        "repository {} has tree {} on disk, the evidence reports {tree}",
                        repo.id, head.tree
                    )),
                    _ => {}
                }
            }
        }
    }
    let ancestors: BTreeSet<Vec<String>> = roots
        .iter()
        .flat_map(|components| (1..components.len()).map(|n| components[..n].to_vec()))
        .collect();
    unexpected_entries(root, &mut Vec::new(), &roots, &ancestors, &mut mismatches);
    mismatches
}

fn unexpected_entries(
    dir: &Path,
    prefix: &mut Vec<String>,
    roots: &BTreeSet<Vec<String>>,
    ancestors: &BTreeSet<Vec<String>>,
    mismatches: &mut Vec<String>,
) {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) => {
            mismatches.push(format!("cannot list {}: {error}", dir.display()));
            return;
        }
    };
    let mut names: Vec<String> = entries
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    for name in names {
        prefix.push(name);
        let path = dir.join(prefix.last().expect("just pushed"));
        if roots.contains(prefix) {
            // A repository root: its content is the repository's.
        } else if ancestors.contains(prefix) {
            let is_real_dir = std::fs::symlink_metadata(&path).is_ok_and(|meta| meta.is_dir());
            if is_real_dir {
                unexpected_entries(&path, prefix, roots, ancestors, mismatches);
            }
            // A symlink or file here is reported against the repository.
        } else {
            mismatches.push(format!(
                "{} is not part of the planned layout",
                prefix.join("/")
            ));
        }
        prefix.pop();
    }
}

/// What Git reports about one repository.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GitHead {
    /// Its top-level directory.
    pub toplevel: std::path::PathBuf,
    /// `HEAD`.
    pub commit: String,
    /// `HEAD^{tree}`.
    pub tree: String,
}

/// Ask Git for `dir`'s top level, `HEAD` and tree. Inherited `GIT_*`
/// variables that would redirect it are removed, and the filesystem monitor
/// (a configurable command) is disabled.
pub fn git_head(dir: &Path) -> Result<GitHead, String> {
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args([
            "-c",
            "core.fsmonitor=false",
            "rev-parse",
            "--show-toplevel",
            "HEAD",
            "HEAD^{tree}",
        ])
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .env_remove("GIT_OBJECT_DIRECTORY")
        .env_remove("GIT_ALTERNATE_OBJECT_DIRECTORIES")
        .env_remove("GIT_COMMON_DIR")
        .stdin(std::process::Stdio::null())
        .reliable_output()
        .map_err(|error| format!("cannot run git: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "git rev-parse failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let mut lines = text.lines();
    let (Some(toplevel), Some(commit), Some(tree)) = (lines.next(), lines.next(), lines.next())
    else {
        return Err(format!("unexpected git rev-parse output: {text:?}"));
    };
    let toplevel = dunce::canonicalize(toplevel).unwrap_or_else(|_| toplevel.into());
    Ok(GitHead {
        toplevel,
        commit: commit.to_string(),
        tree: tree.to_string(),
    })
}
