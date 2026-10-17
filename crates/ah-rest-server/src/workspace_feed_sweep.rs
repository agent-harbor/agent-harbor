// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! **The server's workspace feed sweep** (`specs/Coordinator-Agent.md`
//! § "What it is fed"; `specs/Workspace-Repositories.md` § "Tracked
//! branches"; campaign milestone EP17).
//!
//! The commit producer ([`crate::workspace_feed::CommitProducer`]) sweeps the
//! repositories a [`TrackedRepositorySource`] lists. This module is the source
//! a server uses, [`CatalogTrackedRepositories`], and the wiring that starts
//! the sweep when the server starts ([`start_commit_sweep`]).
//!
//! # Where the tracked repositories come from
//!
//! The branches a workspace tracks are part of its repository membership. For
//! every workspace of the catalog whose enrollment is in force and accepted a
//! source revision, the source plans **every project of the workspace's
//! catalog** at that revision through the workspace's materializer, and each
//! repository of the resulting closure becomes one tracked repository: its
//! URL, and its `track` as the branches. A repository that no project reaches
//! is not in the closure and is not followed; one whose `track` is empty is
//! not followed either.
//!
//! The catalog records the accepted revision as a commit, not the source
//! repository's location, so the server cannot resolve (fetch) the source
//! itself. It plans from the resolution snapshot its preparer recorded for
//! that commit, as an execution profile preview does
//! (`ah_execution_profiles::planner::MaterializerClosurePlanner`): the one
//! `ah workspace materialize` or a launch recorded into the server's project
//! materializer directory. A workspace whose accepted commit nobody resolved
//! yet has nothing to sweep, and is reported once per sweep at debug level;
//! it is swept from the first sweep after its snapshot is recorded. `plan` is
//! pure and runs in the session sandbox, never unconfined.
//!
//! The materializer is the server's built-in plain Git materializer
//! ([`crate::handlers::execution_profiles::builtin_plain_git`]), the one
//! previews select: nothing records which materializer a workspace uses yet,
//! so a workspace whose accepted commit only another materializer resolved
//! has no snapshot here and is not swept. Planning through the materializer a
//! workspace names, and reporting one this server cannot run, is planned with
//! the Reprobuild adapter (Workspace-and-Execution-Profiles WA2b).
//!
//! # Hosted servers
//!
//! The sweep is tenant-global: it reads the catalog across organizations and
//! appends to every organization's log, so it runs on the background login
//! (`AppState::background_db`). On hosted PostgreSQL that login reads the
//! catalog through the SELECT-only
//! [`ah_local_db::HOSTED_WORKSPACE_FEED_SWEEP_POLICY`] and writes the
//! producer's tables through its own policies (`crates/ah-migrate/src/lib.rs`,
//! `WORKSPACE_FEED_SWEEP_PRIVILEGES`). A multi-tenant server sweeps with
//! [`RepositoryUrlPolicy::NetworkOnly`], so a tenant's membership can point the
//! sweep neither at the server's own filesystem nor at what the server's own
//! credentials can read: it fetches anonymous https, http and git URLs only,
//! and every Git process it runs starts from an empty environment with an
//! isolated empty home, no Git configuration, credential helper, netrc,
//! askpass program or SSH agent (`crate::workspace_feed`, "Whose
//! credentials"). It reaches public repositories only; a private one is logged
//! and reported unreachable with Git's reason, and nothing is recorded for it.
//! Nor does it fetch from a non-global address (loopback, private,
//! link-local and the cloud metadata address, …): each repository's host is
//! resolved and vetted before the fetch, which is pinned to the vetted
//! addresses and follows no redirect, unless the server's
//! `workspace-feed.fetch-allow` ([`crate::config::ServerConfig::workspace_feed_fetch_allow`])
//! admits the host or network (`crate::workspace_feed`, "Whose network").
//! Scoped repository credentials, released for one tenant's repository
//! (Workspace-and-Execution-Profiles WA5), will make private repositories
//! reachable. A single-tenant server sweeps as its operator, with the
//! operator's credentials.

use std::path::PathBuf;
use std::sync::Arc;

use ah_local_db::{Database, WorkspaceCatalog};
use ah_project_materializer::protocol::ResolutionSnapshot;
use ah_project_materializer::snapshots::SnapshotStore;
use ah_project_materializer::track::check_tracked_branches;
use ah_project_materializer::{
    PreparerDirs, PreparerOptions, ProjectMaterializerClient, ProjectMaterializerDescriptor,
    ProjectMaterializerPreparer,
};
use async_trait::async_trait;
use tracing::{debug, info, warn};

use crate::config::DeploymentMode;
use crate::state::AppState;
use crate::workspace_feed::{
    CommitProducer, RepositoryUrlPolicy, TrackedRepository, TrackedRepositorySource,
    spawn_commit_sweep,
};

/// The name of the producer's fetch cache under the server's project
/// materializer directory.
pub const FEED_CACHE_DIR: &str = "workspace-feed";

/// The tracked repositories of every enrolled workspace, from the catalog and
/// each workspace's membership (see the module documentation).
pub struct CatalogTrackedRepositories {
    db: Arc<Database>,
    preparer: ProjectMaterializerPreparer,
}

impl CatalogTrackedRepositories {
    /// A source reading the catalog of `db` and planning with `descriptor`
    /// from the snapshots recorded in `dirs`.
    pub fn new(
        db: Arc<Database>,
        descriptor: ProjectMaterializerDescriptor,
        dirs: PreparerDirs,
    ) -> anyhow::Result<Self> {
        let client = ProjectMaterializerClient::new(descriptor)
            .map_err(|error| anyhow::anyhow!("cannot use the materializer: {error}"))?;
        // Unattended preparation never falls back to an unconfined `plan`.
        let options = PreparerOptions {
            fall_back_to_unconfined: false,
            ..PreparerOptions::default()
        };
        Ok(Self {
            db,
            preparer: ProjectMaterializerPreparer::new(client, dirs, options),
        })
    }

    /// The snapshot recorded for `commit`, if one was.
    fn recorded_snapshot(&self, commit: &str) -> anyhow::Result<Option<ResolutionSnapshot>> {
        let id = &self.preparer.client().descriptor().id;
        SnapshotStore::new(&self.preparer.dirs().state_dir)
            .latest_for_commit(id, commit)
            .map_err(|error| anyhow::anyhow!("cannot read the recorded snapshots: {error}"))
    }

    /// The tracked repositories of one workspace, planned from `snapshot`.
    async fn workspace_repositories(
        &self,
        org_id: &str,
        workspace_uid: &str,
        snapshot: &ResolutionSnapshot,
    ) -> anyhow::Result<Vec<TrackedRepository>> {
        // The catalog lists the projects; the plan of no project carries it.
        let catalog = self
            .preparer
            .plan(snapshot, &[], None)
            .await
            .map_err(|error| anyhow::anyhow!("cannot read the project catalog: {error}"))?;
        let projects: Vec<String> =
            catalog.plan.catalog.iter().map(|project| project.name.clone()).collect();
        if projects.is_empty() {
            return Ok(Vec::new());
        }
        let planned =
            self.preparer.plan(snapshot, &projects, None).await.map_err(|error| {
                anyhow::anyhow!("cannot plan the workspace's projects: {error}")
            })?;
        let mut repositories = Vec::new();
        for repository in planned.plan.repositories {
            if repository.track.is_empty() {
                continue;
            }
            // Any materializer reports `track`; the sweep follows only branch
            // names (`git check-ref-format --branch`, no glob, no repeat).
            if let Err(error) = check_tracked_branches(&repository.track) {
                warn!(
                    workspace = %workspace_uid,
                    repository = %repository.id,
                    "workspace feed: the repository's tracked branches are not followed: {error}"
                );
                continue;
            }
            repositories.push(TrackedRepository {
                org_id: org_id.to_string(),
                workspace_uid: workspace_uid.to_string(),
                repository: repository.id,
                url: repository.url,
                branches: repository.track,
            });
        }
        Ok(repositories)
    }
}

#[async_trait]
impl TrackedRepositorySource for CatalogTrackedRepositories {
    async fn tracked_repositories(&self) -> anyhow::Result<Vec<TrackedRepository>> {
        let workspaces = {
            let mut conn = self.db.pool().acquire().await?;
            WorkspaceCatalog::list_enrolled_with_revision(&mut conn).await?
        };
        let mut tracked = Vec::new();
        for workspace in workspaces {
            // The listing admits only active enrollments with a revision; the
            // record is re-checked here rather than trusted.
            let Some(commit) =
                workspace.enrollment.active_source().and_then(|source| source.revision.clone())
            else {
                continue;
            };
            let snapshot = match self.recorded_snapshot(&commit) {
                Ok(Some(snapshot)) => snapshot,
                Ok(None) => {
                    debug!(
                        workspace = %workspace.uid,
                        commit = %commit,
                        "workspace feed: the accepted commit has not been resolved yet; \
                         nothing to sweep"
                    );
                    continue;
                }
                Err(error) => {
                    warn!(workspace = %workspace.uid, "workspace feed: {error:#}");
                    continue;
                }
            };
            // One workspace whose membership cannot be planned does not stop
            // the others from being swept.
            match self.workspace_repositories(&workspace.org_id, &workspace.uid, &snapshot).await {
                Ok(repositories) => tracked.extend(repositories),
                Err(error) => warn!(
                    workspace = %workspace.uid,
                    commit = %commit,
                    "workspace feed: the workspace is not swept: {error:#}"
                ),
            }
        }
        Ok(tracked)
    }
}

/// The URL policy of the server's sweep: anonymous network URLs only, fetched
/// without the server's credentials, on a multi-tenant server; any URL, with
/// the operator's credentials, otherwise ([`RepositoryUrlPolicy`]).
pub fn url_policy(mode: &DeploymentMode) -> RepositoryUrlPolicy {
    match mode {
        DeploymentMode::MultiTenant => RepositoryUrlPolicy::NetworkOnly,
        _ => RepositoryUrlPolicy::AnyUrl,
    }
}

/// Start the workspace feed's commit sweep for `state`, on the background
/// database, every `ServerConfig::workspace_feed_sweep_interval`; the first
/// sweep runs at once. `None` (logged) when the server has no project
/// materializer directory (a multi-tenant server that is not configured with
/// one) or cannot find the `ah` executable that serves the built-in
/// materializer: then nothing declares tracked repositories it could plan.
pub fn start_commit_sweep(state: &AppState) -> Option<tokio::task::JoinHandle<()>> {
    let Some(base) = crate::handlers::execution_profiles::preparer_base(state) else {
        info!("workspace feed: no project materializer directory; the commit sweep is not started");
        return None;
    };
    let Some(descriptor) = crate::handlers::execution_profiles::builtin_plain_git() else {
        warn!("workspace feed: the ah executable was not found; the commit sweep is not started");
        return None;
    };
    let dirs = PreparerDirs {
        cache_dir: base.join("cache"),
        state_dir: base.join("state"),
    };
    let db = Arc::clone(&state.background_db);
    let source = match CatalogTrackedRepositories::new(Arc::clone(&db), descriptor, dirs) {
        Ok(source) => source,
        Err(error) => {
            warn!("workspace feed: the commit sweep is not started: {error:#}");
            return None;
        }
    };
    let cache: PathBuf = base.join(FEED_CACHE_DIR);
    let producer = CommitProducer::new(db, cache)
        .with_url_policy(url_policy(&state.config.deployment_mode))
        .with_fetch_allow_list(state.config.workspace_feed_fetch_allow.clone());
    Some(spawn_commit_sweep(
        Arc::new(producer),
        Arc::new(source),
        state.config.workspace_feed_sweep_interval,
    ))
}
