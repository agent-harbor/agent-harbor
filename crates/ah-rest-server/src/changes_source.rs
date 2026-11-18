// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The real [`ChangesSource`] of the changes sidebar (RS-AREQ10): which branches
//! the workspace's Manager created, and each branch's changes.
//!
//! The orchestration here is pure over two seams so it is tested without a
//! database or a repository:
//!
//! - [`SessionDirectory`]: the session registry's view (id, handle, parents,
//!   workspace, branch, whether it still works);
//! - [`BranchGit`]: what git says about a branch (commits, net change, the
//!   milestones its milestones files declare).
//!
//! Rule for "created by the Manager" (agent-upgrades, 2026-11-18): the session's
//! parent chain reaches a Manager session, or its handle names a Manager as its
//! launcher (`@<manager>` suffix); see [`created_by_manager`]. Its branch is the
//! one its workspace has checked out. Which sessions are Manager sessions is the
//! directory's answer ([`SessionRecord::is_manager`]).

use crate::{
    handlers::changes::{ChangesSource, SessionBranch, created_by_manager},
    review_record::{
        BranchChanges, BranchMeta, BranchStage, ChangedFile, CommitChange, MilestoneRef,
        SpecSnapshot, group_branch_changes,
    },
};
use ah_local_db::TenantContext;
use anyhow::Result;
use async_trait::async_trait;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;

/// One session as the registry knows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionRecord {
    pub id: String,
    /// The handle shown for the session (`host:name`, `host:name@manager`).
    pub handle: Option<String>,
    pub parent_session_ids: Vec<String>,
    /// The session is a Manager session (an event fork of a Manager role).
    pub is_manager: bool,
    /// The repository checkout the session works in; `None` for a session with no workspace.
    pub workspace: Option<PathBuf>,
    /// The branch checked out there; `None` for a session on no branch.
    pub branch: Option<String>,
    /// How far the branch has come.
    pub stage: BranchStage,
    /// The session still works (not finished or removed).
    pub active: bool,
}

#[async_trait]
pub trait SessionDirectory: Send + Sync {
    /// The tenant's sessions.
    async fn sessions(&self, tenant: &TenantContext) -> Result<Vec<SessionRecord>>;
}

/// The net change of a branch against its base, and its commits.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BranchDiff {
    pub net_changed: Vec<ChangedFile>,
    pub net_snapshots: Vec<SpecSnapshot>,
    /// Oldest first.
    pub commits: Vec<CommitChange>,
    pub milestones: Vec<MilestoneRef>,
    /// The branch is already in its base: it has landed and leaves the Manager's list.
    pub landed: bool,
}

#[async_trait]
pub trait BranchGit: Send + Sync {
    /// The repository's display name (its directory name).
    fn repo_name(&self, workspace: &std::path::Path) -> String;
    async fn diff(&self, workspace: &std::path::Path, branch: &str) -> Result<BranchDiff>;
}

pub struct RegistryChangesSource<D, G> {
    directory: D,
    git: G,
}

impl<D: SessionDirectory, G: BranchGit> RegistryChangesSource<D, G> {
    pub fn new(directory: D, git: G) -> Self {
        Self { directory, git }
    }

    async fn branch_of(&self, session: &SessionRecord) -> Result<Option<BranchChanges>> {
        Ok(self.branch_and_landed(session).await?.map(|(branch, _)| branch))
    }

    async fn branch_and_landed(
        &self,
        session: &SessionRecord,
    ) -> Result<Option<(BranchChanges, bool)>> {
        let (Some(workspace), Some(branch)) = (&session.workspace, &session.branch) else {
            return Ok(None);
        };
        let diff = self.git.diff(workspace, branch).await?;
        let landed = diff.landed;
        Ok(Some((
            group_branch_changes(
                BranchMeta {
                    repo: self.git.repo_name(workspace),
                    branch: branch.clone(),
                    session_id: Some(session.id.clone()),
                    session_alias: session.handle.clone(),
                    stage: session.stage,
                },
                &diff.net_changed,
                &diff.net_snapshots,
                &diff.commits,
                &diff.milestones,
            ),
            landed,
        )))
    }
}

/// Whether the parent chain of `session` reaches a Manager session. A cycle or a
/// parent missing from the registry ends the walk.
fn chain_reaches_manager(session: &SessionRecord, by_id: &HashMap<&str, &SessionRecord>) -> bool {
    let mut seen: HashSet<&str> = HashSet::new();
    let mut frontier: Vec<&str> = session.parent_session_ids.iter().map(String::as_str).collect();
    while let Some(id) = frontier.pop() {
        if !seen.insert(id) {
            continue;
        }
        if let Some(parent) = by_id.get(id) {
            if parent.is_manager {
                return true;
            }
            frontier.extend(parent.parent_session_ids.iter().map(String::as_str));
        }
    }
    false
}

/// The active, branch-bearing sessions the Manager created, one per
/// `(workspace, branch)` (the first by id when several work on one branch).
pub fn manager_created_sessions(all: &[SessionRecord]) -> Vec<&SessionRecord> {
    let by_id: HashMap<&str, &SessionRecord> = all.iter().map(|s| (s.id.as_str(), s)).collect();
    let mut chosen: BTreeMap<(&PathBuf, &String), &SessionRecord> = BTreeMap::new();
    for s in all {
        let (Some(ws), Some(branch)) = (&s.workspace, &s.branch) else {
            continue;
        };
        if s.is_manager
            || !s.active
            || !created_by_manager(s.handle.as_deref(), chain_reaches_manager(s, &by_id))
        {
            continue;
        }
        let slot = chosen.entry((ws, branch)).or_insert(s);
        if s.id < slot.id {
            *slot = s;
        }
    }
    chosen.into_values().collect()
}

#[async_trait]
impl<D: SessionDirectory, G: BranchGit> ChangesSource for RegistryChangesSource<D, G> {
    async fn manager_branches(
        &self,
        tenant: &TenantContext,
        conversation: Option<&str>,
    ) -> Result<Vec<BranchChanges>> {
        // The registry carries no conversation link yet; a filter names nothing it can
        // narrow by, so it narrows to nothing rather than silently showing every branch.
        if conversation.is_some() {
            return Ok(Vec::new());
        }
        let all = self.directory.sessions(tenant).await?;
        let mut out = Vec::new();
        for session in manager_created_sessions(&all) {
            // RS-AREQ10: a branch leaves the list when it lands (it is in its base).
            if let Some((branch, landed)) = self.branch_and_landed(session).await? {
                if !landed {
                    out.push(branch);
                }
            }
        }
        Ok(out)
    }

    async fn session_branch(
        &self,
        tenant: &TenantContext,
        session_id: &str,
    ) -> Result<SessionBranch> {
        let all = self.directory.sessions(tenant).await?;
        let Some(session) = all.iter().find(|s| s.id == session_id) else {
            return Ok(SessionBranch::Unknown);
        };
        Ok(match self.branch_of(session).await? {
            Some(branch) => SessionBranch::Branch(Box::new(branch)),
            None => SessionBranch::NoBranch,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::review_record::ChangeStatus;
    use ah_local_db::TenantId;

    fn tenant() -> TenantContext {
        TenantContext::new(TenantId::new("123e4567-e89b-12d3-a456-426614174000").unwrap())
    }

    fn rec(id: &str) -> SessionRecord {
        SessionRecord {
            id: id.to_string(),
            handle: None,
            parent_session_ids: vec![],
            is_manager: false,
            workspace: Some(PathBuf::from(format!("/ws/{id}"))),
            branch: Some(format!("branch-{id}")),
            stage: BranchStage::Working,
            active: true,
        }
    }

    struct Dir(Vec<SessionRecord>);

    #[async_trait]
    impl SessionDirectory for Dir {
        async fn sessions(&self, _: &TenantContext) -> Result<Vec<SessionRecord>> {
            Ok(self.0.clone())
        }
    }

    struct FakeGit;
    struct LandedGit;

    #[async_trait]
    impl BranchGit for LandedGit {
        fn repo_name(&self, _: &std::path::Path) -> String {
            "r".into()
        }
        async fn diff(&self, _: &std::path::Path, _: &str) -> Result<BranchDiff> {
            Ok(BranchDiff {
                landed: true,
                ..BranchDiff::default()
            })
        }
    }

    #[async_trait]
    impl BranchGit for FakeGit {
        fn repo_name(&self, _: &std::path::Path) -> String {
            "agent-harbor".to_string()
        }
        async fn diff(&self, _: &std::path::Path, branch: &str) -> Result<BranchDiff> {
            Ok(BranchDiff {
                net_changed: vec![ChangedFile {
                    path: format!("src/{branch}.rs"),
                    status: ChangeStatus::Added,
                }],
                ..BranchDiff::default()
            })
        }
    }

    fn ids(sessions: &[&SessionRecord]) -> Vec<String> {
        sessions.iter().map(|s| s.id.clone()).collect()
    }

    #[test]
    fn sessions_count_by_manager_ancestry_or_at_manager_handle_and_not_otherwise() {
        let mut manager = rec("mgr");
        manager.is_manager = true;
        manager.branch = None;
        let mut child = rec("child");
        child.parent_session_ids = vec!["mgr".into()];
        let mut grandchild = rec("grandchild");
        grandchild.parent_session_ids = vec!["child".into()];
        let mut by_handle = rec("by-handle");
        by_handle.handle = Some("host:ux-ledger@agent-upgrades".into());
        let loner = rec("loner");
        let all = vec![manager, child, grandchild, by_handle, loner];
        let mut got = ids(&manager_created_sessions(&all));
        got.sort();
        assert_eq!(got, ["by-handle", "child", "grandchild"]);
    }

    #[test]
    fn inactive_branchless_and_manager_sessions_are_left_out_and_a_cycle_ends() {
        let mut mgr = rec("mgr");
        mgr.is_manager = true;
        let mut done = rec("done");
        done.parent_session_ids = vec!["mgr".into()];
        done.active = false;
        let mut nobranch = rec("nobranch");
        nobranch.parent_session_ids = vec!["mgr".into()];
        nobranch.branch = None;
        let mut a = rec("a");
        a.parent_session_ids = vec!["b".into()];
        let mut b = rec("b");
        b.parent_session_ids = vec!["a".into()];
        let all = vec![mgr, done, nobranch, a, b];
        assert!(manager_created_sessions(&all).is_empty());
    }

    #[test]
    fn two_sessions_on_one_branch_make_one_group() {
        let mut mgr = rec("mgr");
        mgr.is_manager = true;
        let mut s1 = rec("s2");
        s1.parent_session_ids = vec!["mgr".into()];
        s1.workspace = Some(PathBuf::from("/ws/shared"));
        s1.branch = Some("feat".into());
        let mut s2 = s1.clone();
        s2.id = "s1".into();
        let all = vec![mgr, s1, s2];
        assert_eq!(ids(&manager_created_sessions(&all)), ["s1"]);
    }

    #[tokio::test]
    async fn manager_scope_returns_every_manager_created_branch_and_the_filter_narrows_to_none() {
        let mut mgr = rec("mgr");
        mgr.is_manager = true;
        let mut a = rec("a");
        a.parent_session_ids = vec!["mgr".into()];
        let mut b = rec("b");
        b.handle = Some("h:b@boss".into());
        b.stage = BranchStage::Landing;
        let src = RegistryChangesSource::new(Dir(vec![mgr, a, b, rec("loner")]), FakeGit);
        let branches = src.manager_branches(&tenant(), None).await.unwrap();
        let names: Vec<&str> = branches.iter().map(|b| b.branch.as_str()).collect();
        assert_eq!(names, ["branch-a", "branch-b"]);
        assert_eq!(branches[1].stage, BranchStage::Landing);
        assert_eq!(branches[0].repo, "agent-harbor");
        assert_eq!(branches[0].record.implementation_files.len(), 1);
        assert!(src.manager_branches(&tenant(), Some("conv")).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_branch_session_is_served_even_when_the_manager_did_not_create_it() {
        let src = RegistryChangesSource::new(Dir(vec![rec("loner")]), FakeGit);
        let SessionBranch::Branch(got) = src.session_branch(&tenant(), "loner").await.unwrap()
        else {
            panic!("a session on a branch has its branch");
        };
        assert_eq!(got.branch, "branch-loner");
        assert_eq!(
            src.session_branch(&tenant(), "missing").await.unwrap(),
            SessionBranch::Unknown
        );
        let mut nb = rec("nb");
        nb.branch = None;
        let src = RegistryChangesSource::new(Dir(vec![nb]), FakeGit);
        assert_eq!(
            src.session_branch(&tenant(), "nb").await.unwrap(),
            SessionBranch::NoBranch,
            "a session on no branch is not an unknown one"
        );
    }

    #[tokio::test]
    async fn a_landed_branch_leaves_the_manager_list_but_its_session_still_serves_it() {
        let mut mgr = rec("mgr");
        mgr.is_manager = true;
        let mut a = rec("a");
        a.parent_session_ids = vec!["mgr".into()];
        let src = RegistryChangesSource::new(Dir(vec![mgr, a]), LandedGit);
        assert!(src.manager_branches(&tenant(), None).await.unwrap().is_empty());
        assert!(matches!(
            src.session_branch(&tenant(), "a").await.unwrap(),
            SessionBranch::Branch(_)
        ));
    }
}
