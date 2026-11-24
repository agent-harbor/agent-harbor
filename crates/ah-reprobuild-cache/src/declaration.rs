// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Declaring a project composable, or refusing to
//! (`specs/Named-Starting-Points.md` § "The Reprobuild backend").
//!
//! Composable means that an artifact for one repository can be combined
//! with those of others, in any order, and moved between checkouts. That is
//! only sound where Reprobuild's keys for the repository are
//! configuration-keyed and path-independent. Two measurements decide it,
//! both Reprobuild's, neither re-derived here:
//!
//! 1. **`repro cache sharing`** (RBC5, `reprobuild.cache-sharing.v1`) says
//!    whether any action of the project can be served to another checkout.
//!    `per-library` is a possibility the project may declare composable on;
//!    `none` is a guarantee that it cannot, and `per-build` (one whole
//!    invocation is the unit) is whole-workspace. A typed `cargo` build and a
//!    CMake project through the Reprobuild generator are `none` as RBC5
//!    measures them, so they are declared whole-workspace.
//! 2. **Path stability**: the key documents (`repro cache key`, RBC4) of
//!    every action, planned in two copies of the project at different paths
//!    and depths, carry the same weak keys and the same input identities.
//!    A project whose keys name its checkout (a generated input embedding the
//!    path) fails here, with the law of the conformance suite it would break
//!    named: `identity-ignores-incidental-paths`.
//!
//! A declaration is a check, not a claim: [`declare_cache_mode`] asks for the
//! mode a project wants and answers it, or refuses with the failing law.
//! Whole-workspace is always allowed (it is the safe default).

use crate::keys;
use crate::repro::{ReproCli, Sharing};
use ah_cache_algebra::conformance::checks;
use ah_cache_algebra::digest::copy_tree;
use ah_cache_algebra::protocol::CacheMode;
use ah_process_output::ReliableOutput;
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// Why a project cannot be declared composable.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeclarationRefusal {
    /// The repository, as the selection names it.
    pub repository: String,
    /// The conformance law the project would break, when the refusal is a
    /// failing law (`identity-ignores-incidental-paths`), and `None` when
    /// Reprobuild says the project's builds cannot be shared at all.
    pub law: Option<&'static str>,
    /// What was found.
    pub reason: String,
}

impl std::fmt::Display for DeclarationRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.law {
            Some(law) => write!(
                f,
                "{} cannot be declared composable: it fails the law {law}: {}",
                self.repository, self.reason
            ),
            None => write!(
                f,
                "{} cannot be declared composable: {}",
                self.repository, self.reason
            ),
        }
    }
}

impl std::error::Error for DeclarationRefusal {}

/// Where [`declare_cache_mode`] puts the copies it plans in.
pub struct DeclarationWork<'a> {
    /// An empty-or-scratch directory it may create copies and an action
    /// cache in.
    pub scratch: &'a Path,
}

/// Answer the declaration `requested` for `projects` (repository id →
/// project directory): [`CacheMode::WholeWorkspace`] is always allowed;
/// [`CacheMode::Composable`] only when every project passes both
/// measurements above. The projects are never written to: they are planned
/// in copies under `work.scratch`.
pub fn declare_cache_mode(
    repro: &ReproCli,
    requested: CacheMode,
    projects: &BTreeMap<String, PathBuf>,
    work: &DeclarationWork<'_>,
) -> Result<CacheMode, DeclarationRefusal> {
    if requested == CacheMode::WholeWorkspace {
        return Ok(CacheMode::WholeWorkspace);
    }
    for (id, project) in projects {
        check_composable(repro, id, project, work.scratch)?;
    }
    Ok(CacheMode::Composable)
}

fn refuse(
    repository: &str,
    law: Option<&'static str>,
    reason: impl Into<String>,
) -> DeclarationRefusal {
    DeclarationRefusal {
        repository: repository.to_string(),
        law,
        reason: reason.into(),
    }
}

fn check_composable(
    repro: &ReproCli,
    id: &str,
    project: &Path,
    scratch: &Path,
) -> Result<(), DeclarationRefusal> {
    let unreadable = |reason: String| refuse(id, None, reason);
    // Two copies of the project at different paths and depths, each its own
    // repository (the engine names a project's root by the nearest `.git`).
    let first = scratch.join("declare-a").join(id);
    let second = scratch.join("declare-b").join("deeper").join("again").join(id);
    for copy in [&first, &second] {
        make_copy(project, copy)
            .map_err(|e| unreadable(format!("cannot copy the project: {e}")))?;
    }
    let action_cache = scratch.join("declare-action-cache");
    // 1. What Reprobuild says can be shared.
    let report = repro.sharing(&first, &action_cache).map_err(unreadable)?;
    match report.sharing {
        Sharing::PerLibrary => {}
        Sharing::None | Sharing::PerBuild => {
            let reasons: Vec<String> = report
                .actions
                .iter()
                .filter(|action| !action.shareable)
                .map(|action| format!("{}: {}", action.id, action.reason))
                .collect();
            return Err(refuse(
                id,
                None,
                format!(
                    "repro cache sharing says {} (whole-workspace is the declaration \
                     for it){}{}",
                    report.sharing.as_str(),
                    if reasons.is_empty() { "" } else { "; " },
                    reasons.join("; ")
                ),
            ));
        }
    }
    // 2. The keys do not depend on where the project is.
    let ids: Vec<&str> = report.actions.iter().map(|action| action.id.as_str()).collect();
    let in_first = signatures(repro, &first, &ids, &action_cache).map_err(unreadable)?;
    let in_second = signatures(repro, &second, &ids, &action_cache).map_err(unreadable)?;
    path_stability(id, &in_first, &in_second)
}

/// The check of the law `identity-ignores-incidental-paths` over the key
/// signatures of one project planned in two places.
pub fn path_stability(
    id: &str,
    first: &BTreeMap<String, Value>,
    second: &BTreeMap<String, Value>,
) -> Result<(), DeclarationRefusal> {
    let differing: Vec<&String> = first
        .iter()
        .filter(|(action, signature)| second.get(*action) != Some(*signature))
        .map(|(action, _)| action)
        .chain(second.keys().filter(|action| !first.contains_key(*action)))
        .collect();
    if differing.is_empty() {
        return Ok(());
    }
    Err(refuse(
        id,
        Some(checks::IDENTITY_INCIDENTAL),
        format!(
            "planned in two checkouts at different paths, the keys of {} differ, so the \
             artifact's identity would change with the path alone",
            differing.iter().map(|a| a.as_str()).collect::<Vec<_>>().join(", ")
        ),
    ))
}

fn signatures(
    repro: &ReproCli,
    project: &Path,
    ids: &[&str],
    action_cache: &Path,
) -> Result<BTreeMap<String, Value>, String> {
    let project =
        std::fs::canonicalize(project).map_err(|e| format!("{}: {e}", project.display()))?;
    let mut signatures = BTreeMap::new();
    for id in ids {
        let document = repro.key(&project, id, action_cache)?;
        let document = keys::normalize(&document, &project);
        signatures.insert((*id).to_string(), keys::signature(&document)?);
    }
    Ok(signatures)
}

fn make_copy(project: &Path, copy: &Path) -> Result<(), String> {
    if copy.exists() {
        std::fs::remove_dir_all(copy).map_err(|e| format!("{}: {e}", copy.display()))?;
    }
    copy_tree(project, copy, &[".git", ".repro"])
        .map_err(|e| format!("{}: {e}", project.display()))?;
    for args in [
        vec!["init", "-q"],
        vec!["add", "-A"],
        vec![
            "-c",
            "user.email=ah-cache@localhost",
            "-c",
            "user.name=ah-cache",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "declaration copy",
        ],
    ] {
        let mut command = Command::new("git");
        command.current_dir(copy).args(&args).stdin(Stdio::null());
        for variable in ah_reprobuild_materializer::repro::REDIRECTING_VARIABLES {
            command.env_remove(variable);
        }
        let output = command.reliable_output().map_err(|e| format!("cannot run git: {e}"))?;
        if !output.status.success() {
            return Err(format!(
                "git {} failed: {}",
                args.join(" "),
                String::from_utf8_lossy(&output.stderr).trim()
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn map(entries: &[(&str, &str)]) -> BTreeMap<String, Value> {
        entries
            .iter()
            .map(|(action, weak)| ((*action).to_string(), json!({"weak": weak, "inputs": "i"})))
            .collect()
    }

    #[test]
    fn equal_signatures_in_two_places_are_stable() {
        let signatures = map(&[("compile", "w"), ("archive", "x")]);
        assert!(path_stability("lib", &signatures, &signatures.clone()).is_ok());
    }

    #[test]
    fn a_signature_that_moves_with_the_path_names_the_law_and_the_action() {
        let refusal = path_stability(
            "lib",
            &map(&[("compile", "w1")]),
            &map(&[("compile", "w2")]),
        )
        .unwrap_err();
        assert_eq!(refusal.law, Some("identity-ignores-incidental-paths"));
        assert!(refusal.to_string().contains("identity-ignores-incidental-paths"));
        assert!(refusal.to_string().contains("compile"));
    }

    #[test]
    fn an_action_only_one_place_plans_is_unstable_too() {
        assert!(
            path_stability("lib", &map(&[("a", "w")]), &map(&[("a", "w"), ("b", "w")])).is_err()
        );
    }

    #[test]
    fn whole_workspace_is_always_allowed_without_asking_repro() {
        // No repro runs: the program does not exist.
        let repro = ReproCli::new("/nonexistent/repro", Path::new("/tmp/store")).unwrap();
        let projects = BTreeMap::from([("lib".to_string(), PathBuf::from("/nonexistent"))]);
        let scratch = tempfile::tempdir().unwrap();
        let mode = declare_cache_mode(
            &repro,
            CacheMode::WholeWorkspace,
            &projects,
            &DeclarationWork {
                scratch: scratch.path(),
            },
        )
        .unwrap();
        assert_eq!(mode, CacheMode::WholeWorkspace);
    }
}
