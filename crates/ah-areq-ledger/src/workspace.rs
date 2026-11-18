// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Gathering a [`LedgerInput`] from a workspace on disk: its repositories'
//! roles, their trees at the role branches and the newest release tag, and
//! the records under `.ah/areqs`.

use std::path::{Path, PathBuf};

use ah_rest_api_contract::areq_ledger::AreqLedgerError;

use crate::ledger::{LedgerInput, RefTree, RepoInput};
use crate::record::read_records;
use crate::source::{
    RepoRoles, SnapshotCache, newest_release_tag, probe_roles, resolve_ref, roles_from_repro,
};

/// Where the repositories' roles come from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RolesSource {
    /// `repro ws branch-roles --json`, falling back to [`RolesSource::Probe`]
    /// when `repro` is missing or fails (the failure is reported).
    Repro,
    /// Probe the branches each repository has (`crate::source::probe_roles`).
    Probe,
    /// Exactly these repositories (tests, and callers that know them).
    Fixed(Vec<RepoRoles>),
}

/// Reads a workspace into a [`LedgerInput`], keeping parsed trees between
/// reads.
#[derive(Debug)]
pub struct WorkspaceReader {
    root: PathBuf,
    roles: RolesSource,
    cache: SnapshotCache,
}

impl WorkspaceReader {
    pub fn new(root: impl Into<PathBuf>, roles: RolesSource) -> Self {
        Self {
            root: root.into(),
            roles,
            cache: SnapshotCache::default(),
        }
    }

    /// The workspace root, which also holds `.ah/areqs`.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Read the workspace as it is now. Never fails: what cannot be read is
    /// in [`LedgerInput::errors`] and the rest is still read.
    pub fn read(&mut self) -> LedgerInput {
        let mut errors = Vec::new();
        let mut missing = Vec::new();
        let roles = match &self.roles {
            RolesSource::Fixed(roles) => roles.clone(),
            RolesSource::Probe => probe_roles(&self.root),
            RolesSource::Repro => match roles_from_repro(&self.root) {
                Ok(roles) if !roles.is_empty() => roles,
                Ok(_) => probe_roles(&self.root),
                Err(message) => {
                    tracing::warn!(%message, "AREQ ledger: falling back to probing branches");
                    probe_roles(&self.root)
                }
            },
        };

        let mut keep = Vec::new();
        let mut repos = Vec::new();
        for roles in roles {
            if !roles.path.exists() {
                // A declared repository that is not checked out here is not
                // read, and the ledger says so (it is incomplete). It does not
                // block approvals, as a read failure does: a workspace's
                // active projects decide which repositories are checked out.
                missing.push(AreqLedgerError {
                    repo: Some(roles.name.clone()),
                    message: format!("not checked out at {}", roles.path.display()),
                });
                continue;
            }
            let mut tree_at =
                |branch: Option<(String, String)>, label: String| -> Option<RefTree> {
                    let (_, commit) = branch?;
                    keep.push((roles.path.clone(), commit.clone()));
                    match self.cache.tree(&roles.path, &commit) {
                        Ok(tree) => Some(RefTree {
                            branch: label,
                            commit,
                            tree,
                        }),
                        Err(message) => {
                            errors.push(AreqLedgerError {
                                repo: Some(roles.name.clone()),
                                message,
                            });
                            None
                        }
                    }
                };
            let unstable =
                roles.unstable.clone().and_then(|b| tree_at(resolve_ref(&roles.path, &b), b));
            let mainline = tree_at(
                resolve_ref(&roles.path, &roles.mainline),
                roles.mainline.clone(),
            );
            let release = newest_release_tag(&roles.path).and_then(|(name, commit)| {
                let label = name.trim_start_matches("refs/tags/").to_string();
                tree_at(Some((name, commit)), label)
            });
            if mainline.is_none() && unstable.is_none() {
                errors.push(AreqLedgerError {
                    repo: Some(roles.name.clone()),
                    message: format!(
                        "neither `{}` nor its unstable branch resolves",
                        roles.mainline
                    ),
                });
            }
            repos.push(RepoInput {
                roles,
                unstable,
                mainline,
                release,
            });
        }
        self.cache.retain(&keep);

        let (records, record_errors) = read_records(&self.root);
        errors.extend(record_errors.into_iter().map(|e| AreqLedgerError {
            repo: None,
            message: format!("{}: {}", e.path.display(), e.message),
        }));
        LedgerInput {
            repos,
            records,
            errors,
            missing,
        }
    }
}
