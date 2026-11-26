// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! **Named starting-point maintenance on the server**
//! (`specs/Named-Starting-Points.md` § "Preparation", "Tracked-ref
//! maintenance"; campaign milestone NSP3, NSP-AREQ2: "defining a starting
//! point and moving a tracked branch results in a prepared, current starting
//! point without further operator steps").
//!
//! The worker runs a **pass** after every workspace feed sweep (the sweep
//! wakes it, [`crate::workspace_feed::spawn_commit_sweep_notifying`]) and on
//! its own cadence when no sweep wakes it. It is started beside the
//! tracked-branch maintenance worker of `[starting-point] tracked-refs`
//! ([`ah_starting_point::branch_maintenance::BranchMaintenanceWorker`]) and,
//! like it, only when configured (`[named-starting-points]`,
//! [`crate::config::NamedStartingPointsConfig`]).
//!
//! # One pass
//!
//! For every valid definition of every enrolled workspace (the
//! `[starting-points]` tables of its DB workspace layer, as the read
//! endpoints list them), whose accepted commit the server has a recorded
//! resolution snapshot of:
//!
//! 1. **Decide, without Git**, whether the starting point is due. It is due
//!    when its key has no publication yet (it was just defined), when the
//!    definition's content digest is not the one the publication's stamp
//!    carries (it was edited), or when one of the stamp's tracked refs has a
//!    head the workspace feed recorded (`workspace_feed_refs`) that differs
//!    from the stamped one (it moved). The heads are the ones the feed's
//!    commit sweep recorded; the server never runs Git to decide staleness.
//!    A ref the definition does not track moving — another repository's, or
//!    another branch of the same one — leaves every stamped head unchanged,
//!    so nothing runs: no fetch, no build, no preparer at all.
//! 2. **Back off** a key whose previous attempts failed: the next attempt
//!    waits [`backoff_for_failure`] (one minute, doubled per further failure,
//!    at most thirty), the policy of the tracked-branch maintenance.
//! 3. **Run [`Preparer::maintain`]** for a due key, with the feed's heads
//!    ([`RecordedRefHeads`]) and [`WhenBusy::ServePrevious`]: the preparer
//!    refuses an untrusted definition's recipe and another materializer than
//!    the built-in plain Git one before anything is fetched
//!    (`Preparer::admit`), takes the key's updater lock (a second updater
//!    builds nothing and the previous publication keeps serving), re-resolves
//!    the workspace source at the accepted commit — which re-pins every
//!    member at its moved ref — and prepares. Both `resolve` and
//!    `materialize` run confined in the session sandbox, with no repository
//!    credential released, reading only the local remotes of a single-tenant
//!    server's membership ([`local_remote_paths`]).
//!
//! The pass runs preparations one at a time, each on a blocking thread of its
//! own (the recipe and the cache backend run synchronously), so the server's
//! runtime threads never wait for a build.
//!
//! # What it records
//!
//! After every pass the worker replaces `<state-dir>/maintenance-status.json`
//! ([`MaintenanceStatus`]): the number of passes, and per key the last
//! outcome, the pass it was decided in, the consecutive failures, the next
//! retry and the publication's baseline. It is the operator's (and the
//! end-to-end test's) view of what the worker decided; the publications,
//! records and stamps themselves are the preparer's state in
//! `<state-dir>/<org id>/`.
//!
//! # Where it does not run
//!
//! A multi-tenant server does not start it: the recipe of a definition runs
//! as the server's account, and version 1 confines only the fetches. A server
//! without a project materializer directory (no recorded snapshots to read
//! the accepted commit's source from) or without its `ah` executable (no
//! plain Git materializer) does not start it either, and logs why.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use ah_execution_profiles::preparation::local_remote_paths;
use ah_local_db::{Database, WorkspaceCatalog, WorkspaceFeedStore};
use ah_named_starting_points::catalog::DefinitionCatalog;
use ah_named_starting_points::prepare::{TRACKED_REFERENCE, shipped_backend};
use ah_named_starting_points::stale::redact_user_information;
use ah_named_starting_points::{
    PreparationOutcome, PreparationRequest, PreparationState, Preparer, Publication,
    RecordedRefHeads, StartingPointDefinition, UpdaterKey, WhenBusy,
};
use ah_project_materializer::protocol::{ResolutionSnapshot, SourceSpec};
use ah_project_materializer::registry::{PLAIN_GIT_ID, ProjectMaterializerDescriptor};
use ah_project_materializer::snapshots::SnapshotStore;
use ah_project_materializer::{
    Isolation, PreparerDirs, PreparerOptions, ProjectMaterializerClient,
    ProjectMaterializerPreparer,
};
use ah_session_subset::{CowProvider, SessionSubsetStore};
use ah_starting_point::branch_maintenance::{BranchMaintenancePolicy, backoff_for_failure};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use tokio::sync::{Mutex, Notify};
use tracing::{debug, info, warn};

use crate::config::{DbLayerSelectors, DeploymentMode, resolve_database_configuration};
use crate::state::AppState;
use crate::workspace_materializers::{builtin_plain_git, server_registry};

/// The status file the worker replaces after every pass, below the state
/// root.
pub const STATUS_FILE: &str = "maintenance-status.json";

/// How long an instance lease of the snapshots provider lasts. The preparer
/// creates no session instance (sessions do), so this bounds only a crashed
/// preparation's leftovers, which the daemon's reaper then reclaims.
#[cfg(any(target_os = "linux", target_os = "macos"))]
const PROVIDER_LEASE_SECS: u64 = 3600;

/// The copy-on-write provider preparation captures baselines with: ZFS
/// through the snapshots daemon, whose resources `owner` (the deployment id)
/// owns. ZFS is a Linux provider with experimental macOS support, so only
/// its daemon client is gated to those two.
///
/// Known defect: session subsets are not yet wired to the platform's real
/// providers, the `ah_fs_snapshots::provider_for` selection (AgentHarborFS
/// on all three operating systems through FUSE, WinFsp or FSKit; Btrfs on
/// Linux; ZFS on Linux with experimental macOS support). Tracked in
/// `issues/2026-11-20-session-subsets-select-only-zfs-and-never-agentharborfs-or-btrfs.org`.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn copy_on_write_provider(owner: String) -> Option<Arc<dyn CowProvider>> {
    Some(Arc::new(ah_session_subset::ZfsDaemonProvider::new(
        ah_fs_snapshots_daemon::client::DaemonClient::new(),
        owner,
        PROVIDER_LEASE_SECS,
    )))
}

/// Without the ZFS daemon client (Windows included) no provider is wired in
/// yet, so preparation takes the spec's fallback path, materializing only the
/// selected closure (`specs/Workspace-Repositories.md` § "Full workspace
/// starting points and session subsets"). This is the known defect above, not
/// the design: AgentHarborFS serves Windows through WinFsp.
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn copy_on_write_provider(_owner: String) -> Option<Arc<dyn CowProvider>> {
    None
}

/// Why a pass ran.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PassTrigger {
    /// A workspace feed sweep finished.
    FeedSwept,
    /// The cadence elapsed with no sweep.
    Scheduled,
}

/// What a pass decided for one key.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum KeyOutcome {
    /// Nothing moved: the preparer was not run.
    Idle,
    /// A new publication replaced the previous one.
    Prepared,
    /// The preparer found the publication current (nothing rebuilt).
    Reused,
    /// Another updater held the key; the previous publication serves.
    InFlight,
    /// The preparation failed; it is retried after the backoff.
    Failed,
    /// Due, but an earlier failure's backoff has not elapsed.
    BackingOff,
    /// The workspace's accepted commit has no recorded resolution yet.
    WaitingForSnapshot,
}

/// One key's state, as the status file reports it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeyStatus {
    /// The organization (the preparation's tenant).
    pub org_id: String,
    /// The updater key.
    pub key: UpdaterKey,
    /// What the last pass decided.
    pub outcome: KeyOutcome,
    /// Why it was due, or why it failed; empty when idle.
    pub message: String,
    /// The pass that decided it.
    pub pass: u64,
    /// Failures since the last success.
    pub consecutive_failures: u32,
    /// When a failed key is retried (RFC 3339).
    pub next_retry_at: Option<String>,
    /// The baseline sessions of the key start from, if published.
    pub baseline_id: Option<String>,
    /// Preparations this worker published for the key since it started.
    #[serde(default)]
    pub preparations: u64,
    /// Why the last of them was due.
    #[serde(default)]
    pub last_preparation: Option<String>,
}

/// The status file ([`STATUS_FILE`]).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MaintenanceStatus {
    /// Passes completed since the worker started.
    pub passes: u64,
    /// What started the last pass.
    pub last_trigger: Option<PassTrigger>,
    /// Keyed by `<org>/<workspace>/<starting point>/<environment>`.
    pub keys: BTreeMap<String, KeyStatus>,
}

impl MaintenanceStatus {
    /// The status file of the state root `state_dir`, if one was written.
    pub fn load(state_dir: &Path) -> Result<Option<Self>, String> {
        let path = state_dir.join(STATUS_FILE);
        match std::fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .map(Some)
                .map_err(|error| format!("{}: {error}", path.display())),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(format!("{}: {error}", path.display())),
        }
    }
}

/// One starting point the worker keeps current.
#[derive(Clone, Debug)]
pub struct MaintenanceTarget {
    /// The owning organization.
    pub org_id: String,
    /// The definition.
    pub definition: StartingPointDefinition,
    /// Whether its layer may have its recipe run.
    pub trusted: bool,
    /// Its layer's scope tag.
    pub origin_scope: String,
    /// The resolution the server recorded for the workspace's accepted
    /// commit, `None` when nobody resolved it yet.
    pub snapshot: Option<ResolutionSnapshot>,
}

/// Why a key is due.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Due {
    /// Never prepared.
    Unpublished,
    /// The definition's content changed.
    DefinitionChanged,
    /// These tracked refs (`<repository>:<branch>`) moved.
    Moved(Vec<String>),
}

impl std::fmt::Display for Due {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unpublished => write!(f, "not prepared yet"),
            Self::DefinitionChanged => write!(f, "the definition changed"),
            Self::Moved(refs) => write!(f, "tracked refs moved: {}", refs.join(", ")),
        }
    }
}

/// Whether `definition`'s key, whose current publication is `publication`,
/// is due, given the heads the feed recorded for its workspace
/// (`(repository, branch)` → commit). Pure: no Git, no preparer.
///
/// A stamped head the feed has no record of (a deleted branch, or a
/// repository the feed stopped following) counts as moved, so the preparer
/// runs and reports it rather than the starting point silently staying on a
/// ref that is gone.
pub fn due(
    definition: &StartingPointDefinition,
    publication: Option<&Publication>,
    recorded: &BTreeMap<(String, String), String>,
) -> Option<Due> {
    let Some(publication) = publication else {
        return Some(Due::Unpublished);
    };
    if publication.stamp.definition_digest != definition.content_digest() {
        return Some(Due::DefinitionChanged);
    }
    let moved: Vec<String> = publication
        .stamp
        .tracked_heads
        .iter()
        .filter(|(reference, stamped)| {
            let Some((repository, branch)) = reference.split_once(':') else {
                return true;
            };
            recorded.get(&(repository.to_string(), branch.to_string())) != stamped.as_ref()
        })
        .map(|(reference, _)| reference.clone())
        .collect();
    (!moved.is_empty()).then_some(Due::Moved(moved))
}

/// The backoff state of one key, in memory.
#[derive(Clone, Debug, Default)]
struct Backoff {
    consecutive_failures: u32,
    next_retry_at: Option<DateTime<Utc>>,
}

/// The worker. Built by [`NamedStartingPointMaintenance::from_state`].
pub struct NamedStartingPointMaintenance {
    db: Arc<Database>,
    state_dir: PathBuf,
    environment: String,
    cadence: Duration,
    policy: BranchMaintenancePolicy,
    materializer: ProjectMaterializerDescriptor,
    dirs: PreparerDirs,
    backoff: Mutex<HashMap<(String, UpdaterKey), Backoff>>,
    status: Mutex<MaintenanceStatus>,
}

impl NamedStartingPointMaintenance {
    /// The worker of a server, or `None` (logged) when it is not configured
    /// or cannot run here (see the module documentation).
    pub fn from_state(state: &AppState) -> Option<Self> {
        let config = state.config.named_starting_points.as_ref()?;
        if matches!(state.config.deployment_mode, DeploymentMode::MultiTenant) {
            warn!(
                "named starting points: maintenance is not started on a multi-tenant server \
                 (a definition's recipe would run as the server's account)"
            );
            return None;
        }
        let Some(base) = crate::handlers::execution_profiles::preparer_base(state) else {
            warn!(
                "named starting points: maintenance is not started: the server has no project \
                 materializer directory to read workspace resolutions from"
            );
            return None;
        };
        let Some(materializer) = builtin_plain_git() else {
            warn!(
                "named starting points: maintenance is not started: the server cannot find its \
                 `ah` executable, which serves the plain Git materializer"
            );
            return None;
        };
        Some(Self {
            db: Arc::clone(&state.background_db),
            state_dir: config.state_dir.clone(),
            environment: config.environment.clone(),
            cadence: config.refresh_cadence,
            policy: BranchMaintenancePolicy::default(),
            materializer,
            dirs: PreparerDirs {
                cache_dir: base.join("cache"),
                state_dir: base.join("state"),
            },
            backoff: Mutex::new(HashMap::new()),
            status: Mutex::new(MaintenanceStatus::default()),
        })
    }

    /// Run passes until the task is aborted: after every sweep `swept`
    /// signals, and every cadence without one. The first pass waits for the
    /// first sweep (or a cadence), so it reads heads the feed recorded.
    pub async fn run(self: Arc<Self>, swept: Arc<Notify>) {
        let start = tokio::time::Instant::now() + self.cadence;
        let mut ticker = tokio::time::interval_at(start, self.cadence);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            let trigger = tokio::select! {
                _ = swept.notified() => PassTrigger::FeedSwept,
                _ = ticker.tick() => PassTrigger::Scheduled,
            };
            self.run_pass(trigger).await;
        }
    }

    /// One pass over every target (see the module documentation).
    pub async fn run_pass(&self, trigger: PassTrigger) -> MaintenanceStatus {
        let pass = self.status.lock().await.passes + 1;
        let targets = match self.targets().await {
            Ok(targets) => targets,
            Err(error) => {
                warn!("named starting points: cannot list the definitions: {error}");
                Vec::new()
            }
        };
        let mut decided = Vec::new();
        for target in targets {
            decided.push(self.maintain_target(&target, pass).await);
        }
        let mut status = self.status.lock().await;
        status.passes = pass;
        status.last_trigger = Some(trigger);
        for mut key_status in decided.into_iter().flatten() {
            let name = format!(
                "{}/{}/{}/{}",
                key_status.org_id,
                key_status.key.workspace,
                key_status.key.starting_point,
                key_status.key.environment
            );
            // The counts run across passes.
            if let Some(previous) = status.keys.get(&name) {
                key_status.preparations = previous.preparations;
                key_status.last_preparation = previous.last_preparation.clone();
            }
            if key_status.outcome == KeyOutcome::Prepared {
                key_status.preparations += 1;
                key_status.last_preparation = Some(key_status.message.clone());
            }
            status.keys.insert(name, key_status);
        }
        if let Err(error) = write_status(&self.state_dir, &status) {
            warn!("named starting points: cannot write the maintenance status: {error}");
        }
        status.clone()
    }

    /// Every valid definition of every enrolled workspace, with the
    /// recorded snapshot of its accepted commit.
    async fn targets(&self) -> Result<Vec<MaintenanceTarget>, String> {
        let workspaces = {
            let mut conn = self.db.pool().acquire().await.map_err(|error| error.to_string())?;
            WorkspaceCatalog::list_enrolled_with_revision(&mut conn)
                .await
                .map_err(|error| error.to_string())?
        };
        let snapshots = SnapshotStore::new(&self.dirs.state_dir);
        let mut targets = Vec::new();
        for workspace in workspaces {
            let Some(source) = workspace.enrollment.active_source() else {
                continue;
            };
            let Some(commit) = source.revision.clone() else {
                continue;
            };
            let selectors = DbLayerSelectors {
                org_id: &workspace.org_id,
                team_key: workspace.team_id.as_deref(),
                workspace_key: Some(&workspace.uid),
                repo_key: None,
            };
            let resolved = match resolve_database_configuration(&self.db, &selectors).await {
                Ok(resolved) => resolved,
                Err(error) => {
                    warn!(
                        workspace = %workspace.uid,
                        "named starting points: the workspace's configuration cannot be read: \
                         {error:#}"
                    );
                    continue;
                }
            };
            let known = server_registry(Some(&resolved))
                .descriptors()
                .map(|descriptor| descriptor.id.clone())
                .collect();
            let catalog = DefinitionCatalog::from_config(
                &resolved.sandbox_effective_config(),
                &workspace.uid,
                &known,
            );
            if catalog.entries.is_empty() {
                continue;
            }
            // The snapshot the plain Git materializer recorded for the
            // accepted commit: the source the preparer re-resolves.
            let snapshot =
                snapshots.latest_for_commit(PLAIN_GIT_ID, &commit).unwrap_or_else(|error| {
                    warn!(
                        workspace = %workspace.uid,
                        "named starting points: cannot read the recorded snapshots: {error}"
                    );
                    None
                });
            for entry in catalog.entries.into_values() {
                let Some(definition) = entry.definition else {
                    debug!(
                        workspace = %workspace.uid,
                        name = %entry.name,
                        "named starting points: an invalid definition is not maintained"
                    );
                    continue;
                };
                targets.push(MaintenanceTarget {
                    org_id: workspace.org_id.clone(),
                    definition,
                    trusted: entry.origin.trusted,
                    origin_scope: entry.origin.scope,
                    snapshot: snapshot.clone(),
                });
            }
        }
        Ok(targets)
    }

    /// The tips the feed recorded for `repositories` of `workspace`.
    async fn recorded_heads(
        &self,
        org_id: &str,
        workspace: &str,
        repositories: Vec<String>,
    ) -> Result<BTreeMap<(String, String), String>, String> {
        let store = WorkspaceFeedStore::new(self.db.pool());
        let mut heads = BTreeMap::new();
        for repository in repositories {
            let tips = store
                .ref_tips(org_id, workspace, &repository)
                .await
                .map_err(|error| format!("recorded heads of {repository}: {error}"))?;
            for (branch, commit) in tips {
                heads.insert((repository.clone(), branch), commit);
            }
        }
        Ok(heads)
    }

    /// Decide and, when due, prepare one target; `None` when its key cannot
    /// even be formed (logged).
    async fn maintain_target(&self, target: &MaintenanceTarget, pass: u64) -> Option<KeyStatus> {
        let definition = &target.definition;
        let key = match UpdaterKey::new(
            &definition.workspace,
            &definition.name,
            &self.environment,
            TRACKED_REFERENCE,
        ) {
            Ok(key) => key,
            Err(error) => {
                warn!(name = %definition.name, "named starting points: {error}");
                return None;
            }
        };
        let mut status = KeyStatus {
            org_id: target.org_id.clone(),
            key: key.clone(),
            outcome: KeyOutcome::Idle,
            message: String::new(),
            pass,
            consecutive_failures: 0,
            next_retry_at: None,
            baseline_id: None,
            preparations: 0,
            last_preparation: None,
        };
        let root = match tenant_root(&self.state_dir, &target.org_id) {
            Ok(root) => root,
            Err(error) => return Some(self.failed(status, error).await),
        };
        let publication = match PreparationState::open(&root).and_then(|s| s.publication(&key)) {
            Ok(publication) => publication,
            Err(error) => return Some(self.failed(status, error.to_string()).await),
        };
        status.baseline_id = publication.as_ref().map(|p| p.baseline_id.clone());

        // 1. Decide from the recorded heads of the stamped refs alone.
        let stamped_repositories = publication
            .iter()
            .flat_map(|p| p.stamp.tracked_heads.keys())
            .filter_map(|reference| reference.split_once(':').map(|(r, _)| r.to_string()))
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .collect::<Vec<_>>();
        let recorded = match self
            .recorded_heads(&target.org_id, &definition.workspace, stamped_repositories)
            .await
        {
            Ok(recorded) => recorded,
            Err(error) => return Some(self.failed(status, error).await),
        };
        let Some(why) = due(definition, publication.as_ref(), &recorded) else {
            return Some(self.succeeded(status, KeyOutcome::Idle, String::new()).await);
        };
        let Some(snapshot) = target.snapshot.clone() else {
            status.outcome = KeyOutcome::WaitingForSnapshot;
            status.message =
                format!("{why}; the workspace's accepted commit has no recorded resolution yet");
            return Some(status);
        };

        // 2. Back off after failures.
        {
            let backoff = self.backoff.lock().await;
            if let Some(state) = backoff.get(&(target.org_id.clone(), key.clone())) {
                if let Some(retry_at) = state.next_retry_at.filter(|at| *at > Utc::now()) {
                    status.outcome = KeyOutcome::BackingOff;
                    status.consecutive_failures = state.consecutive_failures;
                    status.next_retry_at = Some(retry_at.to_rfc3339());
                    status.message = format!("{why}; backing off after a failure");
                    return Some(status);
                }
            }
        }

        // 3. Prepare.
        info!(
            workspace = %key.workspace,
            name = %key.starting_point,
            "named starting points: preparing ({why})"
        );
        let outcome = self.prepare(target, &key, &root, snapshot).await;
        match outcome {
            Ok(PreparationOutcome::Prepared(publication)) => {
                status.baseline_id = Some(publication.baseline_id);
                Some(self.succeeded(status, KeyOutcome::Prepared, why.to_string()).await)
            }
            Ok(PreparationOutcome::Reused(publication)) => {
                status.baseline_id = Some(publication.baseline_id);
                Some(self.succeeded(status, KeyOutcome::Reused, why.to_string()).await)
            }
            Ok(PreparationOutcome::InFlight { .. }) => {
                status.outcome = KeyOutcome::InFlight;
                status.message = format!("{why}; another updater holds the key");
                Some(status)
            }
            Err(error) => Some(self.failed(status, format!("{why}: {error}")).await),
        }
    }

    /// Run [`Preparer::maintain`] for `target` on a blocking thread with a
    /// runtime of its own: the cache backend and the recipe run
    /// synchronously, and the preparer is not `Send`.
    async fn prepare(
        &self,
        target: &MaintenanceTarget,
        key: &UpdaterKey,
        root: &Path,
        snapshot: ResolutionSnapshot,
    ) -> Result<PreparationOutcome, String> {
        // The heads of every repository the accepted membership names (a
        // pure plan of the recorded snapshot), so the stamp covers whatever
        // the re-resolved definition tracks.
        let planner = ProjectMaterializerPreparer::new(
            ProjectMaterializerClient::new(self.materializer.clone())
                .map_err(|error| format!("cannot use the plain Git materializer: {error}"))?,
            self.dirs.clone(),
            PreparerOptions {
                isolation: Isolation::Sandbox,
                fall_back_to_unconfined: false,
                ..PreparerOptions::default()
            },
        );
        let catalog = planner
            .plan(&snapshot, &[], None)
            .await
            .map_err(|error| format!("cannot read the project catalog: {error}"))?
            .plan
            .catalog;
        let projects: Vec<String> = catalog.into_iter().map(|project| project.name).collect();
        let repositories = if projects.is_empty() {
            Vec::new()
        } else {
            planner
                .plan(&snapshot, &projects, None)
                .await
                .map_err(|error| format!("cannot plan the workspace's projects: {error}"))?
                .plan
                .repositories
        };
        let ids: Vec<String> =
            repositories.iter().map(|repository| repository.id.clone()).collect();
        let recorded = self.recorded_heads(&target.org_id, &key.workspace, ids).await?;
        let heads = RecordedRefHeads {
            heads: recorded.into_iter().map(|(at, commit)| (at, Some(commit))).collect(),
        };
        // A single-tenant server's membership is its operator's, so the
        // confined fetches may read its local remotes (the source checkout,
        // the members' `file://` remotes and their alternates).
        let readable = local_remote_paths(
            std::iter::once(snapshot.source.repository.as_str())
                .chain(repositories.iter().map(|repository| repository.url.as_str())),
        );
        let source = SourceSpec {
            repository: snapshot.source.repository.clone(),
            // The accepted commit: the membership it was enrolled at, with
            // each member re-pinned at its ref as it is now.
            revision: snapshot.source.commit.clone(),
        };
        let options = PreparerOptions {
            isolation: Isolation::Sandbox,
            fall_back_to_unconfined: false,
            fetch_isolation: Isolation::Sandbox,
            readable_paths: readable,
            ..PreparerOptions::default()
        };
        let materializer = self.materializer.clone();
        let dirs = self.dirs.clone();
        let root = root.to_path_buf();
        let definition = target.definition.clone();
        let trusted = target.trusted;
        let origin_scope = target.origin_scope.clone();
        let tenant = target.org_id.clone();
        let environment = key.environment.clone();
        tokio::task::spawn_blocking(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .map_err(|error| format!("cannot start the preparation runtime: {error}"))?;
            runtime.block_on(async move {
                let state = PreparationState::open(&root).map_err(|error| error.to_string())?;
                let backend =
                    shipped_backend(&state, definition.cache_mode).map_err(|e| e.to_string())?;
                let owner = std::env::var("AH_DEPLOYMENT_ID")
                    .ok()
                    .filter(|id| !id.is_empty())
                    .unwrap_or_else(|| "ah-local".to_string());
                let views =
                    SessionSubsetStore::new(state.subsets_dir(), copy_on_write_provider(owner))
                        .map_err(|error| error.to_string())?;
                let client = ProjectMaterializerClient::new(materializer)
                    .map_err(|error| format!("cannot use the plain Git materializer: {error}"))?;
                let preparer = Preparer::new(
                    state,
                    ProjectMaterializerPreparer::new(client, dirs, options),
                    Box::new(backend),
                    views,
                    tenant,
                );
                let request = PreparationRequest {
                    definition: &definition,
                    trusted,
                    origin_scope: &origin_scope,
                    environment: &environment,
                    reference: TRACKED_REFERENCE,
                    heads: &heads,
                };
                preparer
                    .maintain(&request, &source, WhenBusy::ServePrevious)
                    .await
                    .map_err(|error| error.to_string())
            })
        })
        .await
        .map_err(|error| format!("the preparation thread failed: {error}"))?
    }

    async fn succeeded(
        &self,
        mut status: KeyStatus,
        outcome: KeyOutcome,
        message: String,
    ) -> KeyStatus {
        self.backoff.lock().await.remove(&(status.org_id.clone(), status.key.clone()));
        status.outcome = outcome;
        status.message = message;
        status
    }

    /// Record a failure of `status`'s key and schedule its retry. The
    /// message is a materializer's or Git's diagnostic and may quote a
    /// remote URL, so any `scheme://user:password@` user information in it
    /// is replaced by `***` before it is logged or written to the status
    /// file (`specs/Named-Starting-Points.md` § "Staleness": errors never
    /// carry a credential).
    async fn failed(&self, mut status: KeyStatus, message: String) -> KeyStatus {
        let message = redact_user_information(&message);
        warn!(
            workspace = %status.key.workspace,
            name = %status.key.starting_point,
            "named starting points: maintenance failed: {message}"
        );
        let mut backoff = self.backoff.lock().await;
        let state = backoff.entry((status.org_id.clone(), status.key.clone())).or_default();
        state.consecutive_failures = state.consecutive_failures.saturating_add(1);
        let wait = backoff_for_failure(
            state.consecutive_failures,
            self.policy.initial_backoff,
            self.policy.max_backoff,
        );
        let retry_at = Utc::now() + chrono::Duration::from_std(wait).unwrap_or_default();
        state.next_retry_at = Some(retry_at);
        status.outcome = KeyOutcome::Failed;
        status.message = message;
        status.consecutive_failures = state.consecutive_failures;
        status.next_retry_at = Some(retry_at.to_rfc3339());
        status
    }
}

/// The preparation state of organization `org_id` below `state_dir`.
pub(crate) fn tenant_root(state_dir: &Path, org_id: &str) -> Result<PathBuf, String> {
    // An organization id names one directory and nothing else.
    let safe = !org_id.is_empty()
        && org_id != "."
        && org_id != ".."
        && org_id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'));
    if !safe {
        return Err(format!(
            "organization {org_id:?} cannot name a preparation state directory"
        ));
    }
    Ok(state_dir.join(org_id))
}

/// Replace the status file: written beside it, then renamed over it.
fn write_status(state_dir: &Path, status: &MaintenanceStatus) -> Result<(), String> {
    std::fs::create_dir_all(state_dir)
        .map_err(|error| format!("create {}: {error}", state_dir.display()))?;
    let mut text = serde_json::to_vec_pretty(status).map_err(|error| error.to_string())?;
    text.push(b'\n');
    let staged = tempfile::NamedTempFile::new_in(state_dir)
        .map_err(|error| format!("stage the status: {error}"))?;
    std::fs::write(staged.path(), &text).map_err(|error| format!("write the status: {error}"))?;
    staged
        .persist(state_dir.join(STATUS_FILE))
        .map_err(|error| format!("publish the status: {}", error.error))?;
    Ok(())
}

/// Start the worker for `state` when it is configured and can run (see the
/// module documentation), woken by `swept` after every workspace feed sweep.
pub fn start(state: &AppState, swept: Arc<Notify>) -> Option<tokio::task::JoinHandle<()>> {
    let worker = NamedStartingPointMaintenance::from_state(state)?;
    info!(
        state_dir = %worker.state_dir.display(),
        environment = %worker.environment,
        "named starting points: maintenance worker started"
    );
    Some(tokio::spawn(Arc::new(worker).run(swept)))
}

#[cfg(test)]
mod tests {
    //! The due decision on real stamps: what moves a starting point and
    //! what does not. The worker itself is exercised end to end by
    //! `tests/nsp3_named_starting_point_maintenance_e2e.rs`.

    use super::*;
    use ah_named_starting_points::PreparationStamp;
    use ah_named_starting_points::parse_definition;
    use std::collections::BTreeSet;

    fn definition(commands: &str) -> StartingPointDefinition {
        let table = serde_json::json!({
            "source": { "workspace": "ws_01JC0000000000000000000000", "subset": "web" },
            "recipe": { "commands": [["sh", "-c", commands]] },
            "cache": { "mode": "whole-workspace" },
        });
        parse_definition("web", &table, &BTreeSet::from(["plain-git".to_string()]))
            .expect("a valid definition")
    }

    fn publication(definition: &StartingPointDefinition, app: &str) -> Publication {
        Publication {
            key: UpdaterKey::new(&definition.workspace, "web", "local", TRACKED_REFERENCE)
                .expect("key"),
            tenant: "org".to_string(),
            baseline_id: "b".to_string(),
            cache_key: "c".to_string(),
            closure: vec!["app".to_string()],
            artifact: "a".to_string(),
            member_artifacts: BTreeMap::new(),
            backend: ah_cache_algebra::records::RecordedBackend {
                name: "whole-workspace".to_string(),
                version: "1".to_string(),
                mode: ah_cache_algebra::protocol::CacheMode::WholeWorkspace,
            },
            stamp: PreparationStamp {
                definition_digest: definition.content_digest(),
                materializer: "plain-git@1".to_string(),
                commit_map: BTreeMap::new(),
                tracked_heads: BTreeMap::from([("app:main".to_string(), Some(app.to_string()))]),
            },
            snapshot_id: None,
            descriptor: None,
            focus: None,
        }
    }

    fn heads(entries: &[(&str, &str, &str)]) -> BTreeMap<(String, String), String> {
        entries
            .iter()
            .map(|(r, b, c)| ((r.to_string(), b.to_string()), c.to_string()))
            .collect()
    }

    #[test]
    fn unpublished_definitions_are_due() {
        let definition = definition("true");
        assert_eq!(
            due(&definition, None, &BTreeMap::new()),
            Some(Due::Unpublished)
        );
    }

    #[test]
    fn only_a_stamped_ref_moving_makes_a_starting_point_due() {
        let definition = definition("true");
        let published = publication(&definition, "c1");
        // Vacuity: the stamped head as recorded is not due.
        assert_eq!(
            due(
                &definition,
                Some(&published),
                &heads(&[("app", "main", "c1")])
            ),
            None
        );
        // Unrelated refs moving: another branch of the repository, another
        // repository.
        assert_eq!(
            due(
                &definition,
                Some(&published),
                &heads(&[
                    ("app", "main", "c1"),
                    ("app", "feature", "x"),
                    ("other", "main", "y")
                ])
            ),
            None
        );
        // The tracked ref moving is.
        assert_eq!(
            due(
                &definition,
                Some(&published),
                &heads(&[("app", "main", "c2")])
            ),
            Some(Due::Moved(vec!["app:main".to_string()]))
        );
        // A tracked ref the feed no longer records is reported, not ignored.
        assert_eq!(
            due(&definition, Some(&published), &BTreeMap::new()),
            Some(Due::Moved(vec!["app:main".to_string()]))
        );
    }

    #[test]
    fn an_edited_definition_is_due() {
        let published = publication(&definition("true"), "c1");
        assert_eq!(
            due(
                &definition("make"),
                Some(&published),
                &heads(&[("app", "main", "c1")])
            ),
            Some(Due::DefinitionChanged)
        );
    }

    /// A failure's diagnostic quoting a remote URL with user information
    /// reaches neither the log nor the status file with it, and the retry
    /// waits one minute after the first failure, doubling, never more than
    /// thirty minutes however often the key fails.
    #[tokio::test]
    async fn failures_are_redacted_and_back_off_within_the_bound() {
        use ah_project_materializer::registry::DescriptorOrigin;
        let dir = tempfile::tempdir().expect("tempdir");
        let worker = NamedStartingPointMaintenance {
            db: Arc::new(Database::open_in_memory().await.expect("database")),
            state_dir: dir.path().to_path_buf(),
            environment: "local".to_string(),
            cadence: Duration::from_secs(60),
            policy: BranchMaintenancePolicy::default(),
            materializer: ProjectMaterializerDescriptor {
                id: PLAIN_GIT_ID.to_string(),
                argv: vec!["/nonexistent".to_string()],
                protocol_version: ah_project_materializer::protocol::PROTOCOL_VERSION,
                config: None,
                required_capabilities: Vec::new(),
                origin: DescriptorOrigin::Builtin,
            },
            dirs: PreparerDirs {
                cache_dir: dir.path().join("cache"),
                state_dir: dir.path().join("state"),
            },
            backoff: Mutex::new(HashMap::new()),
            status: Mutex::new(MaintenanceStatus::default()),
        };
        let definition = definition("true");
        let status = KeyStatus {
            org_id: "org".to_string(),
            key: UpdaterKey::new(&definition.workspace, "web", "local", TRACKED_REFERENCE)
                .expect("key"),
            outcome: KeyOutcome::Idle,
            message: String::new(),
            pass: 1,
            consecutive_failures: 0,
            next_retry_at: None,
            baseline_id: None,
            preparations: 0,
            last_preparation: None,
        };
        let diagnostic = "git fetch --quiet -- https://alice:s3cr3t@git.example.invalid/app.git \
                          failed: fatal: Authentication failed for \
                          'https://alice:s3cr3t@git.example.invalid/app.git/'";
        let minute = chrono::Duration::seconds(60);
        let bound = chrono::Duration::seconds(30 * 60);
        for failures in 1..=12_u32 {
            let before = Utc::now();
            let failed = worker.failed(status.clone(), diagnostic.to_string()).await;
            let after = Utc::now();
            assert_eq!(failed.outcome, KeyOutcome::Failed);
            assert!(
                !failed.message.contains("s3cr3t") && !failed.message.contains("alice"),
                "{}",
                failed.message
            );
            assert!(
                failed.message.contains("***@git.example.invalid/app.git"),
                "{}",
                failed.message
            );
            assert_eq!(failed.consecutive_failures, failures);
            let retry =
                DateTime::parse_from_rfc3339(failed.next_retry_at.as_deref().expect("retry"))
                    .expect("RFC 3339")
                    .with_timezone(&Utc);
            let expected = (minute * 2_i32.pow((failures - 1).min(30))).min(bound);
            assert!(
                retry >= before + expected && retry <= after + expected,
                "failure {failures}: retry at {retry}, expected {expected} after {before}"
            );
        }
    }

    #[test]
    fn organization_ids_name_one_directory() {
        let root = Path::new("/state");
        assert_eq!(tenant_root(root, "org-1").unwrap(), root.join("org-1"));
        for bad in ["", ".", "..", "a/b", "../x"] {
            assert!(tenant_root(root, bad).is_err(), "{bad:?}");
        }
    }

    /// Where the snapshots daemon exists, preparation captures baselines on
    /// ZFS through it; a `None` here would silently send every Unix
    /// preparation down the slower fallback path. Constructing the provider
    /// does not contact the daemon, so this runs on any Linux or macOS host.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn the_unix_copy_on_write_provider_is_zfs_through_the_daemon() {
        let provider = copy_on_write_provider("o".to_string())
            .expect("a Unix host has the ZFS copy-on-write provider");
        assert_eq!(provider.name(), "zfs");
    }
}
