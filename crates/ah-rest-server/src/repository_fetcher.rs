// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! **The repository state fetcher in the server** (`specs/Repository-State-Fetcher.md`;
//! milestone RSF-M1 stage 2).
//!
//! The fetcher itself is `ah_repository_fetcher`; this module gives it what
//! only the server has, and starts it as a dependency task:
//!
//! * [`ServerRepositorySet`], its repository set's sources (§ "Which
//!   repositories"): the checkouts the daemon knows — the catalog's
//!   repositories and the workspaces of tasks and sessions
//!   (`ah_local_db::RepositoryFetcherStore::checkout_activity`) — expanded to
//!   their workspace's member repositories by the workspace detection rules
//!   (`ah_core::workspace::detect_workspace`, `specs/Workspaces.md`
//!   § "Auto-Detection Algorithm"), and every repository of each enrolled
//!   workspace's closure ([`CatalogTrackedRepositories::closure_repositories`]);
//! * [`start_repository_fetcher`], which starts the scheduler on a
//!   single-tenant server (the per-user daemon included) and binds session
//!   finalization to it ([`SessionRepositoryNudge`]): when a session ends,
//!   the remotes of its repositories are nudged, so the model catches the
//!   push the session just made (§ "Nudges");
//! * [`apply_repository_fetcher_settings`], where the `[repository-fetcher]`
//!   keys reach a [`FetcherConfig`] (from the server's TOML file, and from the
//!   daemon's own configuration), and
//!   [`check_repository_fetcher_deployment`], the multi-tenant server's
//!   refusal of `mirror-location = "reprobuild-clones"` (RSF-M1 stage 4).
//!
//! A multi-tenant server does not run it yet: its `NetworkOnly` mode, with
//! the workspace feed's anonymous, vetted and pinned fetches, is RSF-M2. The
//! fetcher's rounds are not daemon activity: it is an in-process task that
//! opens no IPC connection, makes no REST request and launches no session
//! (`specs/Auto-Daemonization.md` § "Activity and idle shutdown").
//!
//! # Where the mirrors are
//!
//! `<state>/repository-fetcher/<org>/<remote id>.git` (§ "Daemon-owned
//! mirrors"; anonymous Git homes under `<state>/repository-fetcher/.scratch`),
//! where `<state>` is the directory of the server's SQLite
//! database file (`daemon.sqlite` for the daemon), and for a server whose
//! database is not a file (PostgreSQL, or an in-memory SQLite database) its
//! project materializer directory. An in-memory database with no project
//! materializer directory configured has no state directory, and the fetcher
//! is not started.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use ah_config_types::repository_fetcher::{
    FetcherFilter, FetcherMirrorLocation, RepositoryFetcherKeyError, RepositoryFetcherSettings,
};
use ah_local_db::{Database, RepositoryFetcherStore};
use ah_project_materializer::PreparerDirs;
use ah_repository_fetcher::{
    CheckoutCandidate, EnrolledRepository, Exclusions, FetcherConfig, FetcherService, MirrorFilter,
    MirrorLocationChoice, RepositoryFetcher, RepositorySetSource, SetInputs,
};
use async_trait::async_trait;
use tracing::{debug, info, warn};

use crate::config::{DeploymentMode, ServerConfig};
use crate::state::AppState;
use crate::workspace_feed_sweep::CatalogTrackedRepositories;

/// The directory of the fetcher's mirrors under the server's state
/// directory.
pub const FETCHER_DIR: &str = "repository-fetcher";

/// Told when a session ends, with the organization and the session's
/// workspace, so the fetcher can nudge the workspace's remotes.
pub trait SessionRepositoryNudge: Send + Sync {
    /// A session whose workspace is `workspace` (on this machine) ended.
    /// Must not block: the work runs on a task of its own.
    fn session_ended(&self, org_id: &str, workspace: &Path);
}

/// The session store's binding to the fetcher, set once when the fetcher
/// starts (the store is built before it). Clones share it.
#[derive(Clone, Default)]
pub struct SessionNudgeSlot(Arc<OnceLock<Arc<dyn SessionRepositoryNudge>>>);

impl std::fmt::Debug for SessionNudgeSlot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("SessionNudgeSlot").field(&self.0.get().is_some()).finish()
    }
}

impl SessionNudgeSlot {
    /// Bind `nudge`; answers whether this call bound it (a slot binds once).
    pub fn bind(&self, nudge: Arc<dyn SessionRepositoryNudge>) -> bool {
        self.0.set(nudge).is_ok()
    }

    /// The bound nudge, when there is one.
    pub fn get(&self) -> Option<&Arc<dyn SessionRepositoryNudge>> {
        self.0.get()
    }
}

/// Session finalization's nudge of the fetcher.
#[derive(Debug, Clone)]
pub struct FetcherNudge(pub Arc<FetcherService>);

impl SessionRepositoryNudge for FetcherNudge {
    fn session_ended(&self, org_id: &str, workspace: &Path) {
        // The scheduler holds no runtime of its own; this runs on the
        // caller's (a session store's terminal status write).
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let service = Arc::clone(&self.0);
        let (org_id, workspace) = (org_id.to_string(), workspace.to_path_buf());
        runtime.spawn(async move {
            match service.request_refresh_for_checkout(&org_id, &workspace).await {
                Ok(outcomes) => debug!(
                    workspace = %workspace.display(),
                    ?outcomes,
                    "repository fetcher: a session ended; its remotes were nudged"
                ),
                Err(error) => warn!(
                    workspace = %workspace.display(),
                    "repository fetcher: cannot nudge a finished session's remotes: {error:#}"
                ),
            }
        });
    }
}

/// The repository set's sources on a server (module documentation).
pub struct ServerRepositorySet {
    db: Arc<Database>,
    catalog: Option<CatalogTrackedRepositories>,
}

impl ServerRepositorySet {
    /// Sources reading `db`, and planning enrolled workspaces from the
    /// resolution snapshots recorded in `dirs` when there are any.
    pub fn new(db: Arc<Database>, dirs: Option<PreparerDirs>) -> Self {
        let catalog = dirs.map(|dirs| CatalogTrackedRepositories::new(Arc::clone(&db), dirs));
        Self { db, catalog }
    }
}

/// The member repositories of the workspace `path` belongs to, by the
/// workspace detection rules: the workspace's VCS-root children (only those
/// its `.ah-workspace` lists, when it lists them), and its root when that is
/// a Git repository itself. `None` when `path` does not exist.
fn expand_path(
    org_id: &str,
    path: &Path,
    last_used: Option<i64>,
) -> Option<Vec<CheckoutCandidate>> {
    if !path.exists() {
        return None;
    }
    let Some(workspace) = ah_core::workspace::detect_workspace(path) else {
        return Some(Vec::new());
    };
    let mut members = ah_core::workspace::enumerate_repos(&workspace.root);
    if let Some(listed) = workspace.config.as_ref().and_then(|config| config.repos.as_ref()) {
        members.retain(|member| {
            member
                .file_name()
                .is_some_and(|name| listed.iter().any(|listed| name == listed.as_str()))
        });
    }
    if workspace.root.join(".git").exists() && !members.contains(&workspace.root) {
        members.push(workspace.root.clone());
    }
    // Only Git checkouts have remotes the fetcher can read.
    members.retain(|member| member.join(".git").exists());
    let workspace_id = (workspace.id_kind == ah_core::workspace::WorkspaceIdKind::Enrolled)
        .then(|| workspace.id.clone());
    Some(
        members
            .into_iter()
            .map(|member| CheckoutCandidate {
                org_id: org_id.to_string(),
                path: member,
                workspace_root: Some(workspace.root.clone()),
                workspace_id: workspace_id.clone(),
                last_used_unix: last_used,
            })
            .collect(),
    )
}

#[async_trait]
impl RepositorySetSource for ServerRepositorySet {
    async fn inputs(&self) -> anyhow::Result<SetInputs> {
        let activity = RepositoryFetcherStore::new(self.db.pool()).checkout_activity().await?;
        let (checkouts, vanished) = tokio::task::spawn_blocking(move || {
            // One candidate per (org, member), with its latest use.
            let mut checkouts: BTreeMap<(String, PathBuf), CheckoutCandidate> = BTreeMap::new();
            let mut vanished = Vec::new();
            for row in activity {
                let path = PathBuf::from(&row.path);
                match expand_path(&row.org_id, &path, row.last_used_unix) {
                    None => vanished.push((row.org_id, path)),
                    Some(members) => {
                        for member in members {
                            checkouts
                                .entry((member.org_id.clone(), member.path.clone()))
                                .and_modify(|known| {
                                    known.last_used_unix =
                                        known.last_used_unix.max(member.last_used_unix);
                                })
                                .or_insert(member);
                        }
                    }
                }
            }
            (checkouts.into_values().collect(), vanished)
        })
        .await?;
        let enrolled = match &self.catalog {
            Some(catalog) => catalog
                .closure_repositories()
                .await?
                .into_iter()
                .map(|repository| EnrolledRepository {
                    org_id: repository.org_id,
                    workspace_id: repository.workspace_uid,
                    url: repository.url,
                })
                .collect(),
            None => Vec::new(),
        };
        Ok(SetInputs {
            checkouts,
            vanished,
            enrolled,
        })
    }

    async fn expand(&self, org_id: &str, path: &Path) -> anyhow::Result<Vec<CheckoutCandidate>> {
        let (org_id, path) = (org_id.to_string(), path.to_path_buf());
        let now = chrono::Utc::now().timestamp();
        Ok(
            tokio::task::spawn_blocking(move || expand_path(&org_id, &path, Some(now)))
                .await?
                .unwrap_or_default(),
        )
    }
}

/// `config` with the `[repository-fetcher]` keys `settings` sets laid over
/// it (`specs/Configuration.md` § "`[repository-fetcher]` Section"): a key
/// the section does not set keeps `config`'s value, which is the reader's
/// built-in default ([`FetcherConfig::daemon`] for the daemon,
/// [`FetcherConfig::server`] for a server). The one place both the server's
/// TOML file and the daemon's `ah` configuration reach a [`FetcherConfig`],
/// so the two cannot read the section differently.
///
/// `exclude` patterns are compiled here, as the scheduler compiles them, so
/// a malformed glob is refused where it is written instead of stopping the
/// fetcher at start. Every other range is checked by
/// [`RepositoryFetcherConfig::validate`](ah_config_types::repository_fetcher::RepositoryFetcherConfig::validate),
/// which produced `settings`.
pub fn apply_repository_fetcher_settings(
    mut config: FetcherConfig,
    settings: &RepositoryFetcherSettings,
) -> Result<FetcherConfig, RepositoryFetcherKeyError> {
    if let Some(enabled) = settings.enabled {
        config.enabled = enabled;
    }
    if let Some(interval) = settings.interval {
        config.interval = interval;
    }
    if let Some(dormant_interval) = settings.dormant_interval {
        config.dormant_interval = dormant_interval;
    }
    if let Some(active_window) = settings.active_window {
        config.active_window = active_window;
    }
    if let Some(max_concurrent) = settings.max_concurrent {
        config.max_concurrent = usize::try_from(max_concurrent).unwrap_or(usize::MAX);
    }
    if let Some(max_per_host) = settings.max_per_host {
        config.max_per_host = usize::try_from(max_per_host).unwrap_or(usize::MAX);
    }
    if let Some(probe_timeout) = settings.probe_timeout {
        config.probe_timeout = probe_timeout;
    }
    if let Some(fetch_timeout) = settings.fetch_timeout {
        config.fetch_timeout = fetch_timeout;
    }
    if let Some(max_backoff) = settings.max_backoff {
        config.max_backoff = max_backoff;
    }
    if let Some(filter) = settings.filter {
        config.filter = match filter {
            FetcherFilter::BlobNone => MirrorFilter::BlobNone,
            FetcherFilter::None => MirrorFilter::None,
        };
    }
    if let Some(exclude) = &settings.exclude {
        // `~/` expands to the daemon's home when the scheduler starts; any
        // absolute directory stands in for it here, since only the glob
        // syntax is checked.
        Exclusions::new(exclude, Some(Path::new("/"))).map_err(|error| {
            RepositoryFetcherKeyError {
                key: "repository-fetcher.exclude".to_string(),
                message: format!("{error:#}"),
            }
        })?;
        config.exclude = exclude.clone();
    }
    if let Some(mirror_retention) = settings.mirror_retention {
        config.mirror_retention = mirror_retention;
    }
    // `reprobuild-clones-root` means something only with
    // `mirror-location = "reprobuild-clones"`; it is kept with the choice so
    // a later layer that only switches the location finds it.
    match settings.mirror_location {
        Some(FetcherMirrorLocation::Daemon) => {
            config.mirror_location = MirrorLocationChoice::Daemon
        }
        Some(FetcherMirrorLocation::ReprobuildClones) => {
            config.mirror_location = MirrorLocationChoice::ReprobuildClones {
                root: settings.reprobuild_clones_root.clone(),
            };
        }
        None => {
            if let (MirrorLocationChoice::ReprobuildClones { root }, Some(configured)) = (
                &mut config.mirror_location,
                &settings.reprobuild_clones_root,
            ) {
                *root = Some(configured.clone());
            }
        }
    }
    Ok(config)
}

/// Refuse a fetcher configuration `mode` may not run: a multi-tenant server
/// with `mirror-location = "reprobuild-clones"`
/// (`specs/Repository-State-Fetcher.md` § "Reprobuild clone-cache mode",
/// rule 9). The pools belong to the user the process runs as, and a server
/// serving many tenants must never write one tenant's fetches into them, so
/// the server refuses to start rather than ignore the key. Checked when the
/// server's TOML file is loaded and again at boot, for a server whose
/// configuration came from elsewhere (`ah server start`'s own
/// configuration).
pub fn check_repository_fetcher_deployment(
    config: &FetcherConfig,
    mode: DeploymentMode,
) -> Result<(), String> {
    if matches!(mode, DeploymentMode::MultiTenant)
        && matches!(
            config.mirror_location,
            MirrorLocationChoice::ReprobuildClones { .. }
        )
    {
        return Err(
            "repository-fetcher.mirror-location = \"reprobuild-clones\" is refused on a \
             multi-tenant server: Reprobuild clone caches belong to the user the server runs \
             as and are never shared with tenants (specs/Repository-State-Fetcher.md, \
             Reprobuild clone-cache mode, rule 9); use mirror-location = \"daemon\""
                .to_string(),
        );
    }
    Ok(())
}

/// The state directory the fetcher's mirrors go under (module
/// documentation), or `None` when the server has none.
pub fn state_dir(config: &ServerConfig) -> Option<PathBuf> {
    let database = config.database_path.as_str();
    let postgres = database.starts_with("postgres://") || database.starts_with("postgresql://");
    let in_memory =
        database.is_empty() || database.contains(":memory:") || database.contains("mode=memory");
    if postgres {
        return crate::handlers::execution_profiles::preparer_base_of(config);
    }
    if in_memory {
        return config.execution.project_materializer_dir.clone();
    }
    let file = database
        .strip_prefix("sqlite://")
        .or_else(|| database.strip_prefix("sqlite:"))
        .unwrap_or(database);
    let file = file.split('?').next().unwrap_or(file);
    let parent = Path::new(file).parent()?;
    Some(if parent.as_os_str().is_empty() {
        PathBuf::from(".")
    } else {
        parent.to_path_buf()
    })
}

/// Start the repository state fetcher for `state` (module documentation):
/// `None` (logged) when it is disabled, the server is multi-tenant, or the
/// server has no state directory. The scheduler runs on the background
/// database and is bound to the session store, so a session's end nudges its
/// repositories' remotes.
pub fn start_repository_fetcher(
    state: &AppState,
) -> Option<(tokio::task::JoinHandle<()>, Arc<FetcherService>)> {
    let config: &FetcherConfig = &state.config.repository_fetcher;
    if !config.enabled {
        info!("repository fetcher: disabled; not started");
        return None;
    }
    if matches!(state.config.deployment_mode, DeploymentMode::MultiTenant) {
        info!("repository fetcher: not started on a multi-tenant server (RSF-M2)");
        return None;
    }
    let Some(base) = state_dir(&state.config) else {
        info!("repository fetcher: the server has no state directory; not started");
        return None;
    };
    let root = base.join(FETCHER_DIR);
    let db = Arc::clone(&state.background_db);
    // `mirror-location`: daemon-owned mirrors, or the user's Reprobuild
    // clone caches with daemon-owned mirrors for the rest (single-tenant
    // only: a multi-tenant server returned above). The clones root follows
    // the server process's own environment.
    let location = match config.mirror_location(&root, None) {
        Ok(location) => location,
        Err(error) => {
            warn!("repository fetcher: not started: {error:#}");
            return None;
        }
    };
    // Anonymous homes (multi-tenant rounds, RSF-M2) under a directory no
    // organization id can name (ids are letters, digits, `-` and `_`).
    let fetcher = Arc::new(RepositoryFetcher::new(
        Arc::clone(&db),
        location,
        config.round_settings(root.join(".scratch")),
    ));
    let source = ServerRepositorySet::new(
        db,
        crate::handlers::execution_profiles::preparer_base(state).map(|base| PreparerDirs {
            cache_dir: base.join("cache"),
            state_dir: base.join("state"),
        }),
    );
    let service = match FetcherService::new(fetcher, Arc::new(source), config.clone()) {
        Ok(service) => service,
        Err(error) => {
            warn!("repository fetcher: not started: {error:#}");
            return None;
        }
    };
    let nudge: Arc<dyn SessionRepositoryNudge> = Arc::new(FetcherNudge(Arc::clone(&service)));
    state.session_store.bind_repository_nudge(nudge);
    Some((service.spawn(), service))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mirrors_live_beside_a_sqlite_file_or_under_an_explicit_materializer_dir() {
        let mut config = ServerConfig {
            database_path: "/var/lib/ah/daemon.sqlite".into(),
            ..ServerConfig::default()
        };
        assert_eq!(state_dir(&config), Some(PathBuf::from("/var/lib/ah")));
        config.database_path = ":memory:".into();
        assert_eq!(state_dir(&config), None, "no state directory of its own");
        config.execution.project_materializer_dir = Some(PathBuf::from("/srv/materializer"));
        assert_eq!(state_dir(&config), Some(PathBuf::from("/srv/materializer")));
    }
}
