// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The [`ClosurePlanner`] backed by a project materializer (WA2).
//!
//! It plans from the latest snapshot the preparer recorded for the
//! workspace's accepted source (`SnapshotStore`) and runs the materializer's
//! `plan` through the preparer, which isolates it like every pure operation
//! (no network, a read-only filesystem). It never calls `resolve`, which
//! fetches: a source nobody resolved yet has no previewable closure, and the
//! preview says so. Nor does it plan from a stale snapshot: when the caller
//! knows the commit the source is at now (a checkout's `HEAD`), only a snapshot
//! of that commit is planned from, and an older one recorded for the same ref
//! is reported as stale.

use ah_project_materializer::protocol::ResolutionSnapshot;
use ah_project_materializer::snapshots::SnapshotStore;
use ah_project_materializer::{
    PreparerDirs, PreparerOptions, ProjectMaterializerClient, ProjectMaterializerDescriptor,
    ProjectMaterializerPreparer,
};
use async_trait::async_trait;

use crate::preview::{ClosurePlanner, PlannedClosure, WorkspaceRef, WorkspaceSourceRevision};

/// Plans closures with one registered materializer.
#[derive(Clone, Debug)]
pub struct MaterializerClosurePlanner {
    descriptor: ProjectMaterializerDescriptor,
    dirs: PreparerDirs,
    options: PreparerOptions,
}

impl MaterializerClosurePlanner {
    /// A planner for `descriptor` over the preparer directories `dirs`.
    pub fn new(
        descriptor: ProjectMaterializerDescriptor,
        dirs: PreparerDirs,
        options: PreparerOptions,
    ) -> Self {
        Self {
            descriptor,
            dirs,
            options,
        }
    }

    /// The recorded snapshot to plan `source` from. Reads only.
    ///
    /// A known commit is authoritative: the closure is planned from a snapshot
    /// of exactly that commit. A snapshot recorded for the same repository and
    /// ref at another commit (the checkout moved since it was last resolved)
    /// is stale; it is reported, never planned from, and never refreshed here,
    /// because resolving fetches.
    fn recorded_snapshot(
        &self,
        source: &WorkspaceSourceRevision,
    ) -> Result<ResolutionSnapshot, String> {
        let id = &self.descriptor.id;
        let store = SnapshotStore::new(&self.dirs.state_dir);
        let unresolved = |described: &str| {
            format!(
                "materializer {id} has not resolved {described} yet; resolving fetches, so a \
                 preview does not do it (a launch or `ah workspace materialize` does)"
            )
        };
        let Some(repository) = &source.repository else {
            let commit = source.commit.as_deref().unwrap_or(&source.revision);
            return store
                .latest_for_commit(id, commit)
                .map_err(|error| error.to_string())?
                .ok_or_else(|| unresolved(&format!("commit {commit}")));
        };
        if let Some(commit) = &source.commit {
            if let Some(snapshot) =
                store.latest_for_commit(id, commit).map_err(|error| error.to_string())?
            {
                return Ok(snapshot);
            }
        }
        let described = format!("{repository} at {}", source.revision);
        match store
            .latest(id, repository, &source.revision)
            .map_err(|error| error.to_string())?
        {
            None => Err(unresolved(&described)),
            Some(snapshot) => match &source.commit {
                Some(commit) if &snapshot.source.commit != commit => Err(format!(
                    "the snapshot materializer {id} last resolved for {described} is of commit \
                     {}, but {described} is now commit {commit}; the stale snapshot is not \
                     planned from, and resolving fetches, so a preview does not refresh it (a \
                     launch or `ah workspace materialize` does)",
                    snapshot.source.commit
                )),
                _ => Ok(snapshot),
            },
        }
    }
}

#[async_trait]
impl ClosurePlanner for MaterializerClosurePlanner {
    async fn plan(
        &self,
        workspace: &WorkspaceRef,
        projects: &[String],
    ) -> Result<PlannedClosure, String> {
        let Some(source) = &workspace.source else {
            return Err(format!(
                "workspace {} has no accepted source to plan from",
                workspace.name
            ));
        };
        let snapshot = self.recorded_snapshot(source)?;
        let client = ProjectMaterializerClient::new(self.descriptor.clone())
            .map_err(|error| error.to_string())?;
        let preparer =
            ProjectMaterializerPreparer::new(client, self.dirs.clone(), self.options.clone());
        let planned = preparer
            .plan(&snapshot, projects, None)
            .await
            .map_err(|error| error.to_string())?;
        Ok(PlannedClosure {
            materializer: self.descriptor.id.clone(),
            plan: planned.plan,
            source: snapshot.source,
            isolation: planned.isolation.as_str().to_string(),
        })
    }
}

#[cfg(test)]
mod tests {
    //! # Mocks
    //!
    //! None. The snapshots are recorded through the production
    //! `SnapshotStore` in a temporary preparer state directory. The
    //! materializer's argv is never run: every case below is decided before
    //! `plan` is invoked, which is the point (a stale or missing snapshot is
    //! reported, not planned from and not refreshed by resolving).

    use super::*;
    use ah_project_materializer::canonical::snapshot_id;
    use ah_project_materializer::protocol::{PROTOCOL_VERSION, ResolvedSource};
    use ah_project_materializer::registry::DescriptorOrigin;

    const ID: &str = "plain-git";

    fn planner(state: &std::path::Path) -> MaterializerClosurePlanner {
        MaterializerClosurePlanner::new(
            ProjectMaterializerDescriptor {
                id: ID.to_string(),
                argv: vec!["/nonexistent/never-run".to_string()],
                protocol_version: PROTOCOL_VERSION,
                config: None,
                required_capabilities: Vec::new(),
                origin: DescriptorOrigin::Builtin,
            },
            PreparerDirs {
                cache_dir: state.join("cache"),
                state_dir: state.join("state"),
            },
            PreparerOptions::default(),
        )
    }

    fn record(state: &std::path::Path, repository: &str, commit: &str) -> ResolutionSnapshot {
        let source = ResolvedSource {
            repository: repository.to_string(),
            revision: "HEAD".to_string(),
            commit: commit.to_string(),
        };
        let data = serde_json::json!({ "pins": { "app": commit } });
        let snapshot = ResolutionSnapshot {
            id: snapshot_id(ID, &source, &data),
            materializer: ID.to_string(),
            source,
            data,
        };
        SnapshotStore::new(&state.join("state")).record(ID, &snapshot).expect("record");
        snapshot
    }

    fn checkout(commit: Option<&str>) -> WorkspaceSourceRevision {
        WorkspaceSourceRevision {
            repository: Some("/srv/checkout".to_string()),
            revision: "HEAD".to_string(),
            commit: commit.map(str::to_string),
        }
    }

    /// A checkout that moved since it was last resolved is reported as stale,
    /// naming both commits, instead of being planned from the old snapshot;
    /// the snapshot of the commit it is at now is used when one was recorded.
    #[test]
    fn a_stale_snapshot_is_reported_not_planned_from() {
        let dir = tempfile::tempdir().expect("temp dir");
        let planner = planner(dir.path());
        let old = record(dir.path(), "/srv/checkout", "1111");

        let stale = planner.recorded_snapshot(&checkout(Some("2222"))).expect_err("stale");
        assert!(
            stale.contains("1111") && stale.contains("2222") && stale.contains("stale"),
            "{stale}"
        );

        // Negative controls: the same commit, or a caller that cannot read
        // the commit, plans from the recorded snapshot.
        assert_eq!(
            planner.recorded_snapshot(&checkout(Some("1111"))),
            Ok(old.clone())
        );
        assert_eq!(planner.recorded_snapshot(&checkout(None)), Ok(old));

        // Once the new commit was resolved (by a launch or `ah workspace
        // materialize`), its snapshot is the one planned from.
        let new = record(dir.path(), "/srv/checkout", "2222");
        assert_eq!(planner.recorded_snapshot(&checkout(Some("2222"))), Ok(new));
    }

    /// An enrolled workspace known only by its commit plans from a snapshot
    /// of that commit, whichever repository spelling resolved it.
    #[test]
    fn a_commit_without_a_snapshot_is_unresolved() {
        let dir = tempfile::tempdir().expect("temp dir");
        let planner = planner(dir.path());
        let recorded = record(dir.path(), "/elsewhere/checkout", "3333");
        let enrolled = |commit: &str| WorkspaceSourceRevision {
            repository: None,
            revision: commit.to_string(),
            commit: Some(commit.to_string()),
        };
        assert_eq!(planner.recorded_snapshot(&enrolled("3333")), Ok(recorded));
        let missing = planner.recorded_snapshot(&enrolled("4444")).expect_err("unresolved");
        assert!(
            missing.contains("has not resolved commit 4444"),
            "{missing}"
        );
    }
}
