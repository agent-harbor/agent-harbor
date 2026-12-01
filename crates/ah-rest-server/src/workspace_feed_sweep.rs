// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! **The server's workspace feed sweep** (`specs/Coordinator-Agent.md`
//! § "What it is fed"; `specs/Workspace-Repositories.md` § "Tracked
//! branches"; campaign milestone EP17).
//!
//! The commit producer ([`crate::workspace_feed::CommitProducer`]) records the
//! repositories a [`TrackedRepositorySource`] lists, from the repository state
//! fetcher's model and mirrors (RSF-M2). This module is the source a server
//! uses, [`CatalogTrackedRepositories`], and the wiring that starts the
//! producer's consumer task beside the server's fetcher
//! ([`start_commit_sweep`]). The same source gives the fetcher's repository
//! set every repository of each enrolled workspace's closure, with the
//! credential reference its membership names
//! ([`CatalogTrackedRepositories::closure_repositories`]), so the fetcher
//! fetches what the feed reads.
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
//! The materializer is the one the workspace names
//! ([`ah_local_db::AcceptedSource::materializer`], recorded by its
//! enrollment; none names the built-in plain Git materializer), looked up in
//! the server's own registry ([`crate::workspace_materializers`]: the built-in
//! plain Git materializer and the trusted `[project-materializers.<id>]`
//! entries of the workspace's database configuration). The snapshot
//! is the one *that* materializer recorded for the accepted commit, so a
//! workspace resolved only by the Reprobuild adapter is swept through it. A
//! workspace whose materializer this server cannot run is **logged and
//! reported** ([`TrackedDeclarations::unswept`], returned by
//! [`crate::workspace_feed::CommitProducer::sweep_declarations`]) with the
//! reason, and is never planned through another materializer.
//!
//! # Hosted servers
//!
//! The producer is tenant-global: it reads the catalog across organizations
//! and appends to every organization's log, so it runs on the background
//! login (`AppState::background_db`), as the fetcher does. On hosted
//! PostgreSQL that login reads the catalog through the SELECT-only
//! [`ah_local_db::HOSTED_WORKSPACE_FEED_SWEEP_POLICY`] and writes the
//! producer's tables through its own policies (`crates/ah-migrate/src/lib.rs`,
//! `WORKSPACE_FEED_SWEEP_PRIVILEGES`). What a multi-tenant server fetches,
//! with whose credentials and from where, is its fetcher's multi-tenant mode
//! ([`RepositoryUrlPolicy::NetworkOnly`]; `crate::repository_fetcher`): a
//! tenant's membership can point it neither at the server's own filesystem
//! nor at what the server's own credentials can read, nor at a non-global
//! address unless the server's `workspace-feed.fetch-allow`
//! ([`crate::config::ServerConfig::workspace_feed_fetch_allow`]) admits it,
//! and a tenant's private repository is fetched only with the credential
//! reference its membership names, from that organization's own store. A
//! single-tenant server fetches as its operator, with the operator's
//! credentials.
//!
//! # The producer's old cache
//!
//! Before RSF-M2 the producer fetched into bare caches of its own under
//! `<project materializer dir>/workspace-feed/`. That directory is retired:
//! [`start_commit_sweep`] removes it ([`retire_feed_cache`]).

use std::path::Path;
use std::sync::Arc;

use ah_local_db::{CatalogWorkspace, Database, WorkspaceCatalog};
use ah_project_materializer::protocol::ResolutionSnapshot;
use ah_project_materializer::registry::ProjectMaterializerRegistry;
use ah_project_materializer::snapshots::SnapshotStore;
use ah_project_materializer::track::check_tracked_branches;
use ah_project_materializer::{
    PreparerDirs, PreparerOptions, ProjectMaterializerClient, ProjectMaterializerPreparer,
};
use async_trait::async_trait;
use tracing::{debug, info, warn};

use crate::config::{DbLayerSelectors, DeploymentMode, resolve_database_configuration};
use crate::state::AppState;
use crate::workspace_feed::{
    CommitProducer, RepositoryUrlPolicy, TrackedDeclarations, TrackedRepository,
    TrackedRepositorySource, UnsweptWorkspace, spawn_commit_sweep_notifying,
};
use crate::workspace_materializers::{select_named, server_registry};
use ah_repository_fetcher::FetcherService;

/// The name of the producer's retired fetch cache under the server's project
/// materializer directory (module documentation, "The producer's old
/// cache").
pub const FEED_CACHE_DIR: &str = "workspace-feed";

/// One repository of an enrolled workspace's closure, tracked or not: what
/// the repository state fetcher fetches for enrolled workspaces
/// ([`CatalogTrackedRepositories::closure_repositories`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClosureRepository {
    /// The owning organization.
    pub org_id: String,
    /// The workspace (`ws_<ULID>`).
    pub workspace_uid: String,
    /// The repository's identifier within the workspace.
    pub repository: String,
    /// Where it is fetched from.
    pub url: String,
    /// The credential reference its membership names (never a secret).
    pub credential: Option<String>,
}

/// The tracked repositories of every enrolled workspace, from the catalog and
/// each workspace's membership (see the module documentation).
pub struct CatalogTrackedRepositories {
    db: Arc<Database>,
    dirs: PreparerDirs,
    options: PreparerOptions,
}

impl CatalogTrackedRepositories {
    /// A source reading the catalog of `db` and planning each workspace
    /// through the materializer it names, from the snapshots recorded in
    /// `dirs`.
    pub fn new(db: Arc<Database>, dirs: PreparerDirs) -> Self {
        // Unattended preparation never falls back to an unconfined `plan`.
        let options = PreparerOptions {
            fall_back_to_unconfined: false,
            ..PreparerOptions::default()
        };
        Self { db, dirs, options }
    }

    /// Plan with `options` instead of the unattended default. For a host that
    /// has no session sandbox (the sandbox is Linux-only), which cannot
    /// confine `plan` and so cannot run the sweep as the server does; the
    /// server's own wiring ([`start_commit_sweep`]) never calls it.
    pub fn with_preparer_options(mut self, options: PreparerOptions) -> Self {
        self.options = options;
        self
    }

    /// The registry for `workspace`: the built-in and operator-registered
    /// materializers, and, only when the workspace names one they do not hold,
    /// the trusted entries of its database configuration (the registration
    /// route of `[project-materializers.<id>]`). A configuration that cannot
    /// be read is part of the reason a materializer is not found.
    async fn registry_for(
        &self,
        workspace: &CatalogWorkspace,
        named: Option<&str>,
    ) -> (ProjectMaterializerRegistry, Option<String>) {
        let registry = server_registry(None);
        if select_named(&registry, named).is_ok() {
            return (registry, None);
        }
        let selectors = DbLayerSelectors {
            org_id: &workspace.org_id,
            team_key: workspace.team_id.as_deref(),
            workspace_key: Some(&workspace.uid),
            repo_key: None,
        };
        match resolve_database_configuration(&self.db, &selectors).await {
            Ok(resolved) => (server_registry(Some(&resolved)), None),
            Err(error) => (
                registry,
                Some(format!(
                    "its database configuration cannot be read: {error:#}"
                )),
            ),
        }
    }

    /// The snapshot `preparer`'s materializer recorded for `commit`, if one
    /// was.
    fn recorded_snapshot(
        preparer: &ProjectMaterializerPreparer,
        commit: &str,
    ) -> anyhow::Result<Option<ResolutionSnapshot>> {
        let id = &preparer.client().descriptor().id;
        SnapshotStore::new(&preparer.dirs().state_dir)
            .latest_for_commit(id, commit)
            .map_err(|error| anyhow::anyhow!("cannot read the recorded snapshots: {error}"))
    }

    /// The tracked repositories of one workspace, planned from `snapshot`;
    /// with `whole_closure`, every repository of the closure, tracked or not
    /// (the repository state fetcher fetches every branch of each,
    /// `specs/Repository-State-Fetcher.md` § "Which repositories").
    async fn workspace_repositories(
        preparer: &ProjectMaterializerPreparer,
        org_id: &str,
        workspace_uid: &str,
        snapshot: &ResolutionSnapshot,
        whole_closure: bool,
    ) -> anyhow::Result<Vec<(TrackedRepository, Option<String>)>> {
        // The catalog lists the projects; the plan of no project carries it.
        let catalog = preparer
            .plan(snapshot, &[], None)
            .await
            .map_err(|error| anyhow::anyhow!("cannot read the project catalog: {error}"))?;
        let projects: Vec<String> =
            catalog.plan.catalog.iter().map(|project| project.name.clone()).collect();
        if projects.is_empty() {
            return Ok(Vec::new());
        }
        let planned = preparer
            .plan(snapshot, &projects, None)
            .await
            .map_err(|error| anyhow::anyhow!("cannot plan the workspace's projects: {error}"))?;
        let mut repositories = Vec::new();
        for repository in planned.plan.repositories {
            if whole_closure {
                repositories.push((
                    TrackedRepository {
                        org_id: org_id.to_string(),
                        workspace_uid: workspace_uid.to_string(),
                        repository: repository.id,
                        url: repository.url,
                        branches: repository.track,
                    },
                    repository.credential,
                ));
                continue;
            }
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
            repositories.push((
                TrackedRepository {
                    org_id: org_id.to_string(),
                    workspace_uid: workspace_uid.to_string(),
                    repository: repository.id,
                    url: repository.url,
                    branches: repository.track,
                },
                repository.credential,
            ));
        }
        Ok(repositories)
    }

    /// Plan one workspace through the materializer it names.
    async fn plan_workspace(
        &self,
        workspace: &CatalogWorkspace,
        commit: &str,
        named: Option<&str>,
        whole_closure: bool,
    ) -> Result<Vec<(TrackedRepository, Option<String>)>, String> {
        let (registry, configuration_problem) = self.registry_for(workspace, named).await;
        let descriptor =
            select_named(&registry, named).map_err(|reason| match configuration_problem {
                Some(problem) => format!("{reason} ({problem})"),
                None => reason,
            })?;
        let client = ProjectMaterializerClient::new(descriptor)
            .map_err(|error| format!("cannot use the materializer: {error}"))?;
        let preparer =
            ProjectMaterializerPreparer::new(client, self.dirs.clone(), self.options.clone());
        let id = preparer.client().descriptor().id.clone();
        let snapshot = match Self::recorded_snapshot(&preparer, commit) {
            Ok(Some(snapshot)) => snapshot,
            Ok(None) => {
                debug!(
                    workspace = %workspace.uid,
                    commit = %commit,
                    materializer = %id,
                    "workspace feed: the accepted commit has not been resolved yet by its \
                     materializer; nothing to sweep"
                );
                return Ok(Vec::new());
            }
            Err(error) => return Err(format!("{error:#}")),
        };
        Self::workspace_repositories(
            &preparer,
            &workspace.org_id,
            &workspace.uid,
            &snapshot,
            whole_closure,
        )
        .await
        .map_err(|error| format!("{error:#}"))
    }

    /// Every repository of every enrolled workspace's closure, tracked or
    /// not: what the repository state fetcher fetches for enrolled
    /// workspaces (`specs/Repository-State-Fetcher.md` § "Which
    /// repositories", item 1), each with the credential reference its
    /// membership names, which a multi-tenant fetcher fetches it with
    /// (§ "Credentials", "Per-tenant credentials"). A workspace that cannot
    /// be planned is logged and contributes nothing.
    pub async fn closure_repositories(&self) -> anyhow::Result<Vec<ClosureRepository>> {
        let (declarations, credentials) = self.collect(true).await?;
        Ok(declarations
            .repositories
            .into_iter()
            .zip(credentials)
            .map(|(repository, credential)| ClosureRepository {
                org_id: repository.org_id,
                workspace_uid: repository.workspace_uid,
                repository: repository.repository,
                url: repository.url,
                credential,
            })
            .collect())
    }

    /// The repositories of every enrolled workspace: the tracked ones, or
    /// with `whole_closure` all of them; and, in the same order, the
    /// credential reference each one's membership names.
    async fn collect(
        &self,
        whole_closure: bool,
    ) -> anyhow::Result<(TrackedDeclarations, Vec<Option<String>>)> {
        let workspaces = {
            let mut conn = self.db.pool().acquire().await?;
            WorkspaceCatalog::list_enrolled_with_revision(&mut conn).await?
        };
        let mut declarations = TrackedDeclarations::default();
        let mut credentials = Vec::new();
        for workspace in workspaces {
            // The listing admits only active enrollments with a revision; the
            // record is re-checked here rather than trusted.
            let Some(source) = workspace.enrollment.active_source() else {
                continue;
            };
            let Some(commit) = source.revision.clone() else {
                continue;
            };
            let named = source.materializer.clone();
            // One workspace that cannot be planned does not stop the others
            // from being swept, and is reported rather than skipped.
            match self.plan_workspace(&workspace, &commit, named.as_deref(), whole_closure).await {
                Ok(repositories) => {
                    for (repository, credential) in repositories {
                        declarations.repositories.push(repository);
                        credentials.push(credential);
                    }
                }
                Err(reason) => {
                    warn!(
                        workspace = %workspace.uid,
                        commit = %commit,
                        materializer = named.as_deref().unwrap_or("plain-git"),
                        "workspace feed: the workspace is not swept: {reason}"
                    );
                    declarations.unswept.push(UnsweptWorkspace {
                        org_id: workspace.org_id.clone(),
                        workspace_uid: workspace.uid.clone(),
                        materializer: named,
                        reason,
                    });
                }
            }
        }
        Ok((declarations, credentials))
    }
}

#[async_trait]
impl TrackedRepositorySource for CatalogTrackedRepositories {
    async fn tracked_repositories(&self) -> anyhow::Result<Vec<TrackedRepository>> {
        Ok(self.declarations().await?.repositories)
    }

    async fn declarations(&self) -> anyhow::Result<TrackedDeclarations> {
        Ok(self.collect(false).await?.0)
    }
}

/// The URL policy of the server's repository state fetcher, which the feed
/// consumes: anonymous network URLs only, fetched without the server's
/// credentials (a tenant's own credential reference aside), on a
/// multi-tenant server; any URL, with the operator's credentials, otherwise
/// ([`RepositoryUrlPolicy`]).
pub fn url_policy(mode: &DeploymentMode) -> RepositoryUrlPolicy {
    match mode {
        DeploymentMode::MultiTenant => RepositoryUrlPolicy::NetworkOnly,
        _ => RepositoryUrlPolicy::AnyUrl,
    }
}

/// Remove the producer's retired fetch cache, `<base>/workspace-feed`
/// (module documentation, "The producer's old cache"), and answer whether
/// there was one. A symbolic link there is removed itself, never followed.
pub fn retire_feed_cache(base: &Path) -> std::io::Result<bool> {
    let cache = base.join(FEED_CACHE_DIR);
    match std::fs::symlink_metadata(&cache) {
        Ok(metadata) if metadata.is_dir() => std::fs::remove_dir_all(&cache).map(|()| true),
        Ok(_) => std::fs::remove_file(&cache).map(|()| true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

/// Start the workspace feed's commit producer for `state`, a consumer of
/// `fetcher` (the server's repository state fetcher), on the background
/// database ([`crate::workspace_feed::spawn_commit_sweep`]): a pass at once,
/// then one whenever the fetcher reports a change to a declared repository's
/// remote, and one every `repository-fetcher.interval`
/// ([`ah_repository_fetcher::FetcherConfig::interval`]). Removes the
/// producer's retired cache first. `None` (logged) when the server has no
/// project materializer directory (a multi-tenant one that is not configured
/// with one): then there are no recorded resolutions it could plan from.
pub fn start_commit_sweep(
    state: &AppState,
    fetcher: &Arc<FetcherService>,
) -> Option<tokio::task::JoinHandle<()>> {
    start_commit_sweep_notifying(state, fetcher, None)
}

/// [`start_commit_sweep`], waking `swept` after every pass
/// ([`crate::workspace_feed::spawn_commit_sweep_notifying`]): the server
/// passes the named starting-point maintenance worker's wake-up
/// ([`crate::named_starting_point_maintenance`]).
pub fn start_commit_sweep_notifying(
    state: &AppState,
    fetcher: &Arc<FetcherService>,
    swept: Option<Arc<tokio::sync::Notify>>,
) -> Option<tokio::task::JoinHandle<()>> {
    let Some(base) = crate::handlers::execution_profiles::preparer_base(state) else {
        info!(
            "workspace feed: no project materializer directory; the commit producer is not started"
        );
        return None;
    };
    match retire_feed_cache(&base) {
        Ok(true) => info!(
            cache = %base.join(FEED_CACHE_DIR).display(),
            "workspace feed: removed the producer's retired fetch cache"
        ),
        Ok(false) => {}
        Err(error) => warn!(
            cache = %base.join(FEED_CACHE_DIR).display(),
            "workspace feed: cannot remove the producer's retired fetch cache: {error}"
        ),
    }
    let dirs = PreparerDirs {
        cache_dir: base.join("cache"),
        state_dir: base.join("state"),
    };
    let db = Arc::clone(&state.background_db);
    // Which materializers can be run is decided per workspace, from the one it
    // names: a server that cannot find its `ah` executable still records the
    // workspaces that name another materializer, and reports the others.
    let source = CatalogTrackedRepositories::new(Arc::clone(&db), dirs);
    let producer = CommitProducer::new(db, Arc::clone(fetcher.fetcher()));
    Some(spawn_commit_sweep_notifying(
        Arc::new(producer),
        Arc::new(source),
        fetcher.config().interval,
        swept,
    ))
}
