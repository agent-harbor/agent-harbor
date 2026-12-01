// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Gathering a [`LedgerInput`] from a workspace on disk: its repositories'
//! roles, their trees at the role branches, the active branches and the
//! newest release tag, the AREQ writes prepared on `areq/*` branches, and
//! the `ah agent areq track` entries of the Manager Journal.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use ah_rest_api_contract::areq_ledger::AreqLedgerError;

use crate::active_branches::declared_branches;
use crate::journal::read_tracking;
use crate::ledger::{LedgerInput, PendingEdit, RefTree, RepoInput};
use crate::source::{
    PREFERRED_REMOTE, RepoRoles, SnapshotCache, git as source_git, newest_release_tag, probe_roles,
    resolve_ref, roles_from_repro,
};
use crate::spec_edit::{BRANCH_PREFIX, EditKind};
use chrono::{DateTime, Utc};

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
    session_branches: Vec<String>,
    /// The repositories the last read found checked out, which
    /// [`WorkspaceReader::fingerprint`] watches.
    last_paths: Vec<PathBuf>,
}

impl WorkspaceReader {
    pub fn new(root: impl Into<PathBuf>, roles: RolesSource) -> Self {
        Self {
            root: root.into(),
            roles,
            cache: SnapshotCache::default(),
            session_branches: Vec::new(),
            last_paths: Vec::new(),
        }
    }

    /// The workspace root, which also holds the Manager Journal.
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

        self.last_paths =
            roles.iter().filter(|r| r.path.exists()).map(|r| r.path.clone()).collect();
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
                active: Vec::new(),
                edits: Vec::new(),
            });
        }
        self.read_active_branches(&mut repos, &mut keep, &mut errors);
        for repo in repos.iter_mut() {
            repo.edits = self.read_edits(&repo.roles, &mut keep, &mut errors);
        }
        self.cache.retain(&keep);

        let (tracking, journal_errors) = read_tracking(&self.root);
        errors.extend(journal_errors);
        LedgerInput {
            repos,
            tracking,
            errors,
            missing,
            session_branches: self.session_branches.clone(),
        }
    }

    /// The prepared AREQ writes of one repository: its `areq/*` branches,
    /// local and on the remote, one entry per branch name.
    fn read_edits(
        &mut self,
        roles: &RepoRoles,
        keep: &mut Vec<(PathBuf, String)>,
        errors: &mut Vec<AreqLedgerError>,
    ) -> Vec<PendingEdit> {
        let remote_prefix = format!("refs/remotes/{PREFERRED_REMOTE}/");
        let listing = match source_git(
            &roles.path,
            &[
                "for-each-ref",
                "--format=%(refname)%00%(objectname)%00%(committerdate:iso-strict)%00%(contents:trailers:key=Areq-Target,valueonly,separator=%x2C)%00%(contents:trailers:key=Areq-By,valueonly,separator=%x2C)%00%(parent)",
                &format!("refs/heads/{BRANCH_PREFIX}"),
                &format!("{remote_prefix}{BRANCH_PREFIX}"),
            ],
        ) {
            Ok(listing) => listing,
            Err(message) => {
                errors.push(AreqLedgerError {
                    repo: Some(roles.name.clone()),
                    message,
                });
                return Vec::new();
            }
        };
        // branch -> (local ref line, remote commit)
        let mut local: BTreeMap<String, Vec<String>> = BTreeMap::new();
        let mut remote: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for line in listing.lines() {
            let fields: Vec<String> = line.split('\0').map(|f| f.trim().to_string()).collect();
            let Some(name) = fields.first() else {
                continue;
            };
            if let Some(branch) = name.strip_prefix("refs/heads/") {
                local.insert(branch.to_string(), fields.clone());
            } else if let Some(branch) = name.strip_prefix(&remote_prefix) {
                remote.insert(branch.to_string(), fields.clone());
            }
        }
        let names: BTreeSet<String> = local.keys().chain(remote.keys()).cloned().collect();
        let mut edits = Vec::new();
        for branch in names {
            let Some((kind, _)) = EditKind::of_branch(&branch) else {
                continue;
            };
            let fields =
                local.get(&branch).or_else(|| remote.get(&branch)).cloned().unwrap_or_default();
            let field = |i: usize| fields.get(i).cloned().filter(|f| !f.is_empty());
            let Some(commit) = field(1) else {
                continue;
            };
            let at = field(2)
                .and_then(|d| DateTime::parse_from_rfc3339(&d).ok())
                .map(|d| d.with_timezone(&Utc))
                .unwrap_or_else(Utc::now);
            let pushed = remote.get(&branch).and_then(|r| r.get(1)) == Some(&commit);
            keep.push((roles.path.clone(), commit.clone()));
            match self.cache.tree(&roles.path, &commit) {
                Ok(tree) => edits.push(PendingEdit {
                    kind,
                    branch: branch.clone(),
                    commit,
                    at,
                    parent: field(5).and_then(|p| p.split_whitespace().next().map(String::from)),
                    target: field(3),
                    by: field(4),
                    local: local.contains_key(&branch),
                    pushed,
                    tree,
                }),
                Err(message) => errors.push(AreqLedgerError {
                    repo: Some(roles.name.clone()),
                    message,
                }),
            }
        }
        edits
    }

    /// A digest of every ref of the repositories the last read found
    /// (branches, remote-tracking branches and tags), or `None` before the
    /// first read. It changes when anything is pushed, fetched, committed or
    /// tagged, so a caller can recompute as soon as it does instead of
    /// waiting for its timer (`specs/Manager-Agent.md` `FM-AREQ40`: "Events
    /// (a push, a journal entry, a spec edit) only tell the server to
    /// recompute sooner"). One `git for-each-ref` per repository; no tree is
    /// read.
    pub fn fingerprint(&self) -> Option<String> {
        use sha2::{Digest, Sha256};
        if self.last_paths.is_empty() {
            return None;
        }
        let mut hasher = Sha256::new();
        for path in &self.last_paths {
            hasher.update(path.to_string_lossy().as_bytes());
            let refs = source_git(
                path,
                &[
                    "for-each-ref",
                    "--format=%(objectname) %(refname)",
                    "refs/heads",
                    "refs/remotes",
                    "refs/tags",
                ],
            )
            .unwrap_or_else(|error| format!("unreadable: {error}"));
            hasher.update(refs.as_bytes());
        }
        Some(hasher.finalize().iter().map(|b| format!("{b:02x}")).collect())
    }

    /// The branches live sessions work on (from the server's session
    /// registry): read, and active, whatever the plans say (`FM-AREQ43`).
    pub fn set_session_branches(&mut self, branches: Vec<String>) {
        self.session_branches = branches;
    }

    /// Read every active branch in every repository that has it: the
    /// `:landing_branch:` of a plan that is not completed, on any tree read
    /// so far, and the session branches. A plan found on a newly read
    /// branch may declare another, so this repeats until no new branch
    /// appears (bounded, since names come from finitely many trees).
    fn read_active_branches(
        &mut self,
        repos: &mut [RepoInput],
        keep: &mut Vec<(PathBuf, String)>,
        errors: &mut Vec<AreqLedgerError>,
    ) {
        let mut wanted: BTreeSet<String> = self.session_branches.iter().cloned().collect();
        let mut tried: BTreeSet<String> = BTreeSet::new();
        loop {
            wanted.extend(declared_branches(
                repos.iter().flat_map(|r| r.working().into_iter().chain(r.active.iter())),
            ));
            let new: Vec<String> = wanted.difference(&tried).cloned().collect();
            if new.is_empty() {
                break;
            }
            for branch in new {
                tried.insert(branch.clone());
                for repo in repos.iter_mut() {
                    let is_role = repo.roles.unstable.as_deref() == Some(branch.as_str())
                        || repo.roles.mainline == branch;
                    if is_role {
                        continue;
                    }
                    let Some((_, commit)) = resolve_ref(&repo.roles.path, &branch) else {
                        continue;
                    };
                    keep.push((repo.roles.path.clone(), commit.clone()));
                    match self.cache.tree(&repo.roles.path, &commit) {
                        Ok(tree) => {
                            repo.active.push(RefTree {
                                branch: branch.clone(),
                                commit,
                                tree,
                            });
                            repo.active.sort_by(|a, b| a.branch.cmp(&b.branch));
                        }
                        Err(message) => errors.push(AreqLedgerError {
                            repo: Some(repo.roles.name.clone()),
                            message,
                        }),
                    }
                }
            }
        }
    }
}
