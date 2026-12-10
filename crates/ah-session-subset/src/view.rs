// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Baselines, session instances, publication and cleanup.
//!
//! State lives in one directory ([`SessionSubsetStore`]):
//!
//! - `baselines/<id>.json`: a [`BaselineRecord`];
//! - `instances/<id>.json`: an [`InstanceRecord`], written as `preparing`
//!   (with the `--name` of the branch it will be) *before* the instance is
//!   created, rewritten as `published` only after parking and verification,
//!   and as `ended` at teardown;
//! - `plans/<id>.json`: the plan the finishing helper carries out inside the
//!   instance's branch ([`crate::finish`]);
//! - `instances/<id>.lock`: held (an exclusive `flock`) for as long as a
//!   preparation runs, so cleanup can tell a running preparation from a
//!   crashed one;
//! - `fallback/<id>/`: instances of the fallback path.
//!
//! Every record is replaced atomically (written beside, then `rename(2)`), so
//! a crash leaves either the old or the new record, never a torn one.
//! Publication is the rewrite to `published`: a session root that was never
//! published is never offered to a session, and cleanup discards it.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use ah_domain_types::sandbox::SandboxKind;
use ah_domain_types::workspace_starting_point::WorkspaceStartingPointDescriptor;
use ah_execution_profiles::session_policy::parking_dir;
use ah_process_output::ReliableOutput;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::SessionSubsetError;
use crate::abort_points::{STAGE_CLONED, STAGE_PARKED, STAGE_VERIFIED, abort_point};
use crate::finish::{
    CacheDelivery, FinishSubsetPlan, FinishSubsetReport, finish_subset, verify_heads,
};
use crate::focus::{ViewPathFocus, check_focus, focus_parking_dir, refuse_enforced};
use crate::isolation::{ExecutorPlacement, SelectionIsolation, decide_selection_isolation};
use crate::layout::{RepositoryLayout, TenantClonesCache, canonical, classify_repository};
use crate::ops::{Capture, CreatedBranch, FinishTarget, SubsetOperations};

/// One repository of a baseline.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubsetRepository {
    /// The stable repository id (also its parking name).
    pub id: String,
    /// Its path relative to the workspace root.
    pub path: String,
    /// The commit the baseline holds.
    pub commit: String,
}

/// A published, immutable baseline.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BaselineRecord {
    /// The baseline id.
    pub id: String,
    /// The descriptor's cache key.
    pub cache_key: String,
    /// The tenant it was prepared for.
    pub tenant: String,
    /// The prepared directory (canonical); hidden on hosted executors.
    pub root: PathBuf,
    /// The repositories it holds, sorted by id.
    pub repositories: Vec<SubsetRepository>,
    /// Each repository's Git layout, by id.
    pub layouts: BTreeMap<String, RepositoryLayout>,
    /// The copy-on-write provider that captured it, if any.
    pub provider: Option<String>,
    /// The snapshot `ah snapshot create` captured it as, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot: Option<String>,
    /// The provider's own name for that snapshot (a ZFS
    /// `<dataset>@<snapshot>`), for operators.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot_native: Option<String>,
    /// Why it has no snapshot (Q6: the probed providers' notes, or the
    /// capture's failure); every instance falls back with this reason.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallback_reason: Option<String>,
    /// The image handle of a baseline captured before session subsets
    /// composed the shared operations (WA3's ZFS provider). Such a baseline
    /// is not branched any more: its instances take the fallback, and the
    /// key's next preparation replaces it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image: Option<Value>,
}

/// A workspace whose layouts and commits were checked and whose recipe ran
/// ([`SessionSubsetStore::build_baseline`]), not yet captured or recorded.
#[derive(Debug)]
pub struct BuiltBaseline {
    id: String,
    cache_key: String,
    tenant: String,
    root: PathBuf,
    repositories: Vec<SubsetRepository>,
    layouts: BTreeMap<String, RepositoryLayout>,
}

impl BuiltBaseline {
    /// The baseline id it will be recorded under.
    pub fn id(&self) -> &str {
        &self.id
    }

    /// The built workspace root (canonical).
    pub fn root(&self) -> &Path {
        &self.root
    }
}

/// Where an instance is in its life.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum InstancePhase {
    /// Being prepared; not offered to any session.
    Preparing,
    /// Published: the session's view, possibly in use.
    Published,
    /// Torn down; cleanup removes it.
    Ended,
}

/// How the instance was produced, as the session reports it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "path", rename_all = "kebab-case")]
pub enum PreparationPath {
    /// A copy-on-write clone of the baseline with excluded repositories
    /// parked.
    Clone {
        /// The provider (`zfs`, `btrfs`, ...).
        provider: String,
    },
    /// The slower path: only the selected closure materialized into a fresh
    /// directory.
    Fallback {
        /// Why the clone path was not taken.
        reason: String,
    },
}

/// The record of one session instance.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstanceRecord {
    /// The instance id.
    pub id: String,
    /// The session it was prepared for.
    pub session_id: String,
    /// The baseline it derives from.
    pub baseline_id: String,
    /// Its phase.
    pub phase: InstancePhase,
    /// The session root: on the clone path the branch's `exec_path`, where
    /// the provider created the working copy (host-side bookkeeping); on
    /// the fallback path the materialized directory.
    pub root: PathBuf,
    /// The `--name` of the instance's branch, recorded before the branch is
    /// created so a crashed preparation's branch can still be deleted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    /// The instance branch's id, once `ah branch create` reported it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch_id: Option<String>,
    /// The daemon endpoint of a branch isolated by process interposition
    /// (visible only to processes bound to it).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interpose_endpoint: Option<PathBuf>,
    /// Where the instance was for the steps run inside it
    /// (`AH_BRANCH_PATH`), as the finishing helper reported it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch_path: Option<PathBuf>,
    /// How long parking took, in milliseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parking_ms: Option<u64>,
    /// The provider handle of an instance cloned before session subsets
    /// composed the shared operations (WA3's ZFS provider). Its clone is an
    /// `ephemeral-workspace` the snapshots daemon's lease reaper reclaims.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handle: Option<Value>,
    /// The selected repositories (the closure the session sees).
    pub selected: Vec<String>,
    /// The parked repositories.
    pub parked: Vec<String>,
    /// The guarantee the selection carries.
    pub selection_isolation: SelectionIsolation,
    /// How the instance was produced.
    pub preparation_path: PreparationPath,
    /// The sandbox's hidden paths for this session.
    pub hidden_paths: Vec<PathBuf>,
    /// The path subset of one selected repository the view holds (a sparse
    /// working tree, focus-only); absent when every selected repository is
    /// whole.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub focus: Option<ViewPathFocus>,
}

/// Materializes only a selected closure into a fresh directory (the fallback
/// path). On a server this is the project materializer's `materialize` of the
/// authorized plan for the selection.
pub trait ClosureMaterializer {
    /// Materialize `repositories` (each at its commit, at its path) under
    /// `destination`, which exists and is empty.
    fn materialize(
        &self,
        repositories: &[SubsetRepository],
        destination: &Path,
    ) -> Result<(), String>;
}

/// A request for a session subset.
pub struct SessionSubsetRequest<'a> {
    /// The session.
    pub session_id: String,
    /// The baseline to derive from.
    pub baseline_id: String,
    /// The repositories the session sees: the selection and its dependency
    /// closure, as `plan` returned it.
    pub selection: Vec<String>,
    /// Where the session runs.
    pub placement: ExecutorPlacement,
    /// The session's sandbox backend.
    pub backend: SandboxKind,
    /// The OS of the host the sandbox runs on.
    pub host_os: String,
    /// The closure materializer for the fallback path.
    pub fallback: Option<&'a dyn ClosureMaterializer>,
    /// A path subset of one selected repository: its working tree becomes a
    /// sparse checkout of these directories (focus-only; refused for a
    /// session that needs `enforced` isolation).
    pub focus: Option<ViewPathFocus>,
    /// A cache artifact to deliver into the instance before it is published
    /// (a named starting point's), inside the branch like parking.
    pub cache: Option<CacheDelivery>,
}

/// A published session subset: the only way to a session's first sandboxed
/// command, so that command cannot start before parking, verification and
/// publication are done.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PublishedSessionSubset {
    record: InstanceRecord,
}

impl PublishedSessionSubset {
    /// The instance record.
    pub fn record(&self) -> &InstanceRecord {
        &self.record
    }

    /// The session root.
    pub fn session_root(&self) -> &Path {
        &self.record.root
    }

    /// The sandbox's hidden paths.
    pub fn hidden_paths(&self) -> &[PathBuf] {
        &self.record.hidden_paths
    }

    /// The selection isolation the session records.
    pub fn selection_isolation(&self) -> SelectionIsolation {
        self.record.selection_isolation
    }

    /// How the instance was produced.
    pub fn preparation_path(&self) -> &PreparationPath {
        &self.record.preparation_path
    }

    /// The instance's branch id (the clone path), which `ah branch exec`
    /// enters.
    pub fn branch_id(&self) -> Option<&str> {
        self.record.branch_id.as_deref()
    }

    /// The session sandbox configuration: the session root writable, the
    /// view's hidden paths hidden, `readable_paths` readable.
    #[cfg(target_os = "linux")]
    pub fn sandbox_config(
        &self,
        readable_paths: Vec<PathBuf>,
        network: sandbox_core::SessionNetwork,
    ) -> sandbox_core::SessionSandboxConfig {
        sandbox_core::SessionSandboxConfig {
            writable_paths: vec![self.record.root.clone()],
            readable_paths,
            hidden_paths: self.record.hidden_paths.clone(),
            network,
        }
    }

    /// Start the session's first sandboxed command in this view.
    #[cfg(target_os = "linux")]
    pub async fn launch_first_command(
        &self,
        readable_paths: Vec<PathBuf>,
        network: sandbox_core::SessionNetwork,
        command: &sandbox_core::SessionCommand,
    ) -> Result<sandbox_core::SandboxedChild, SessionSubsetError> {
        let sandbox =
            sandbox_core::SessionSandbox::new(self.sandbox_config(readable_paths, network))
                .map_err(|error| SessionSubsetError::Sandbox(error.to_string()))?;
        sandbox
            .spawn(command)
            .await
            .map_err(|error| SessionSubsetError::Sandbox(error.to_string()))
    }
}

/// What a cleanup pass did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CleanupReport {
    /// Instances destroyed (ended, or crashed before publication).
    pub removed_instances: Vec<String>,
    /// Baselines released.
    pub removed_baselines: Vec<String>,
    /// Baselines asked to be retired but kept, because a session references
    /// them.
    pub kept_baselines: Vec<String>,
}

/// The session-subset state of one executor.
pub struct SessionSubsetStore {
    state_dir: PathBuf,
    ops: Option<Arc<dyn SubsetOperations>>,
    tenant_cache: Option<TenantClonesCache>,
    /// Executor directories that may hold excluded repositories or what
    /// derives from them (a preparer's state, a materializer's cache):
    /// hidden from every `enforced` session.
    private_paths: Vec<PathBuf>,
}

impl SessionSubsetStore {
    /// A store in `state_dir` (created if missing) composing `ops`; `None`
    /// composes nothing: every baseline is recorded without a snapshot and
    /// every instance takes the fallback, finished in this process.
    pub fn new(
        state_dir: impl Into<PathBuf>,
        ops: Option<Arc<dyn SubsetOperations>>,
    ) -> Result<Self, SessionSubsetError> {
        let state_dir = state_dir.into();
        for sub in ["baselines", "instances", "plans", "fallback"] {
            std::fs::create_dir_all(state_dir.join(sub))
                .map_err(|error| SessionSubsetError::io(format!("create {sub} state"), error))?;
        }
        let state_dir = canonical(&state_dir)?;
        Ok(Self {
            state_dir,
            ops,
            tenant_cache: None,
            private_paths: Vec::new(),
        })
    }

    /// Hide `paths` from every `enforced` (hosted) session as well: executor
    /// directories beside the baselines that may hold an excluded
    /// repository or content derived from it, such as a named starting
    /// point preparer's state and its materializer's cache
    /// (`specs/Workspace-Repositories.md` § "What a narrowed selection
    /// guarantees"). A relative path is taken against the current
    /// directory. Each is resolved when a session is prepared (a directory
    /// created later is covered; one that does not exist then holds nothing
    /// to hide). A session's own root below one of them stays reachable.
    pub fn with_private_paths(mut self, paths: impl IntoIterator<Item = PathBuf>) -> Self {
        for path in paths {
            let path = std::path::absolute(&path).unwrap_or(path);
            if !self.private_paths.contains(&path) {
                self.private_paths.push(path);
            }
        }
        self
    }

    /// Restrict alternates to the tenant's directory of `cache` (hosted
    /// executors keep one clones cache per tenant).
    pub fn with_tenant_clones_cache(mut self, cache: TenantClonesCache) -> Self {
        self.tenant_cache = Some(cache);
        self
    }

    // ---- Baselines --------------------------------------------------------

    /// Publish the prepared workspace at `root` as baseline `id` of
    /// `descriptor`: check every closure repository's layout and commit, run
    /// the descriptor's build recipe in `root`, capture it with the provider
    /// and record it. A layout that is neither supported layout is refused
    /// before anything is run or written.
    pub fn publish_baseline(
        &self,
        id: &str,
        descriptor: &WorkspaceStartingPointDescriptor,
        root: &Path,
    ) -> Result<BaselineRecord, SessionSubsetError> {
        let built = self.build_baseline(id, descriptor, root)?;
        self.publish_built_baseline(built)
    }

    /// The first half of [`Self::publish_baseline`]: check every closure
    /// repository's layout and commit and run the descriptor's build recipe
    /// in `root`. Nothing is captured or recorded; the result is the only way
    /// to [`Self::publish_built_baseline`], so a baseline is never captured
    /// from a workspace whose recipe did not finish. The preparation of a
    /// named starting point (NSP3) runs its cache backend between the halves.
    pub fn build_baseline(
        &self,
        id: &str,
        descriptor: &WorkspaceStartingPointDescriptor,
        root: &Path,
    ) -> Result<BuiltBaseline, SessionSubsetError> {
        check_id(id)?;
        let root = canonical(root)?;
        let tenant_cache = match &self.tenant_cache {
            Some(cache) => Some(cache.dir_for(&descriptor.tenant)?),
            None => None,
        };
        let mut repositories = Vec::new();
        let mut layouts = BTreeMap::new();
        for repo_id in &descriptor.inputs.closure {
            let entry = descriptor.inputs.commit_map.get(repo_id).ok_or_else(|| {
                SessionSubsetError::InvalidRequest(format!(
                    "closure repository {repo_id} has no commit map entry"
                ))
            })?;
            check_id(repo_id)?;
            let layout =
                classify_repository(&root, Path::new(&entry.path), tenant_cache.as_deref())?;
            repositories.push(SubsetRepository {
                id: repo_id.clone(),
                path: entry.path.clone(),
                commit: entry.commit.clone(),
            });
            layouts.insert(repo_id.clone(), layout);
        }
        repositories.sort_by(|a, b| a.id.cmp(&b.id));
        verify_heads(&root, repositories.iter())?;
        run_recipe(&root, descriptor)?;
        Ok(BuiltBaseline {
            id: id.to_string(),
            cache_key: descriptor.cache_key(),
            tenant: descriptor.tenant.clone(),
            root,
            repositories,
            layouts,
        })
    }

    /// The second half of [`Self::publish_baseline`]: capture the built
    /// workspace (`ah snapshot create`, through the operations) and record
    /// it as a baseline. A root no copy-on-write provider serves, and a
    /// failed capture, record the baseline without a snapshot and with the
    /// reason (Q6), so its instances take the fallback. The record is
    /// written last, atomically, so a crash before it leaves no baseline.
    pub fn publish_built_baseline(
        &self,
        built: BuiltBaseline,
    ) -> Result<BaselineRecord, SessionSubsetError> {
        let BuiltBaseline {
            id,
            cache_key,
            tenant,
            root,
            repositories,
            layouts,
        } = built;
        let (provider, snapshot, snapshot_native, fallback_reason) = match &self.ops {
            Some(ops) => match ops.capture(&format!("baseline-{id}"), &root) {
                Capture::Snapshot {
                    snapshot_id,
                    provider,
                    native,
                } => (Some(provider), Some(snapshot_id), native, None),
                Capture::NoCopyOnWrite { reason } => (None, None, None, Some(reason)),
            },
            None => (None, None, None, Some(NO_OPERATIONS.to_string())),
        };
        let record = BaselineRecord {
            id: id.clone(),
            cache_key,
            tenant,
            root,
            repositories,
            layouts,
            provider,
            snapshot,
            snapshot_native,
            fallback_reason,
            image: None,
        };
        write_atomically(&self.baseline_path(&id), &record)?;
        Ok(record)
    }

    /// Whether a baseline record `id` exists.
    pub fn has_baseline(&self, id: &str) -> Result<bool, SessionSubsetError> {
        check_id(id)?;
        Ok(self.baseline_path(id).is_file())
    }

    /// Every baseline record.
    pub fn baselines(&self) -> Result<Vec<BaselineRecord>, SessionSubsetError> {
        let mut records = Vec::new();
        let dir = self.state_dir.join("baselines");
        let entries = std::fs::read_dir(&dir)
            .map_err(|error| SessionSubsetError::io("list baselines", error))?;
        for entry in entries {
            let path =
                entry.map_err(|error| SessionSubsetError::io("list baselines", error))?.path();
            if path.extension().is_some_and(|e| e == "json") {
                if let Some(record) = read_json(&path)? {
                    records.push(record);
                }
            }
        }
        records.sort_by(|a: &BaselineRecord, b| a.id.cmp(&b.id));
        Ok(records)
    }

    /// The baseline `id`.
    pub fn baseline(&self, id: &str) -> Result<BaselineRecord, SessionSubsetError> {
        check_id(id)?;
        read_json(&self.baseline_path(id))?
            .ok_or_else(|| SessionSubsetError::UnknownBaseline(id.into()))
    }

    // ---- Session instances ------------------------------------------------

    /// Prepare and publish the session subset of `request`.
    ///
    /// Refused before anything is prepared when the isolation the placement
    /// needs is unavailable on the backend. Otherwise: record the instance as
    /// `preparing`, clone it from the baseline (or, without a provider,
    /// materialize only the selected closure), park every excluded
    /// repository, verify the layout, and publish. Each step is an abort
    /// point in test builds.
    pub fn prepare(
        &self,
        request: &SessionSubsetRequest<'_>,
    ) -> Result<PublishedSessionSubset, SessionSubsetError> {
        let isolation =
            decide_selection_isolation(request.placement, request.backend, &request.host_os)?;
        let baseline = self.baseline(&request.baseline_id)?;
        let (selected, excluded) = split_selection(&baseline, &request.selection)?;
        let focused = match &request.focus {
            None => None,
            Some(focus) => {
                refuse_enforced(focus, isolation)?;
                check_focus(focus)?;
                let repository =
                    selected.iter().find(|repo| repo.id == focus.repository).ok_or_else(|| {
                        SessionSubsetError::InvalidRequest(format!(
                            "the path focus is on {}, which the selection does not hold",
                            focus.repository
                        ))
                    })?;
                Some((focus.clone(), repository.path.clone()))
            }
        };

        let instance_id = format!("{}-{}", sanitize(&request.session_id), unique_suffix());
        let lock = self.lock_instance(&instance_id)?;
        let record_path = self.instance_path(&instance_id);

        let mut record = InstanceRecord {
            id: instance_id.clone(),
            session_id: request.session_id.clone(),
            baseline_id: baseline.id.clone(),
            phase: InstancePhase::Preparing,
            root: PathBuf::new(),
            branch: None,
            branch_id: None,
            interpose_endpoint: None,
            branch_path: None,
            parking_ms: None,
            handle: None,
            selected: selected.iter().map(|r| r.id.clone()).collect(),
            parked: Vec::new(),
            selection_isolation: isolation,
            preparation_path: PreparationPath::Fallback {
                reason: String::new(),
            },
            hidden_paths: Vec::new(),
            focus: None,
        };
        let plan = FinishSubsetPlan {
            selected: selected.iter().map(|r| (*r).clone()).collect(),
            excluded: excluded.iter().map(|r| (*r).clone()).collect(),
            park: false,
            focus: focused.clone(),
            cache: request.cache.clone(),
        };

        let report = match self.clone_source(&baseline)? {
            CloneSource::Branch {
                ops,
                snapshot,
                provider,
            } => {
                // The branch's handle is recorded before the branch exists, so
                // a crash during `ah branch create` leaves a record cleanup
                // can delete it by; `ah branch create` itself commits the
                // branch's cleanup obligation before it allocates.
                let name = instance_branch_name(&instance_id);
                record.branch = Some(name.clone());
                record.preparation_path = PreparationPath::Clone {
                    provider: provider.clone(),
                };
                write_atomically(&record_path, &record)?;
                let created = ops.create_branch(&name, &snapshot, &baseline.root)?;
                record.branch_id = Some(created.branch_id.clone());
                record.interpose_endpoint = created.interpose_endpoint.clone();
                // An interpose branch's `exec_path` is the daemon's address
                // for it, which a host process need not be able to resolve
                // (the branch is visible only to processes bound to it):
                // it is recorded as reported.
                record.root = if created.interpose_endpoint.is_some() {
                    created.exec_path.clone()
                } else {
                    canonical(&created.exec_path)?
                };
                write_atomically(&record_path, &record)?;
                // The instance branches with the provider that captured the
                // baseline, and only that one (step 2).
                if !same_provider(&created.provider, &provider) {
                    let deleted = ops.delete_branch(&created.branch_id);
                    return Err(SessionSubsetError::Provider(format!(
                        "`ah branch create --from-snapshot {snapshot}` made branch {} with \
                         provider {}, but baseline {} was captured with {provider}; the branch \
                         is deleted{}",
                        created.branch_id,
                        created.provider,
                        baseline.id,
                        match deleted {
                            Ok(()) => String::new(),
                            Err(error) => format!(" (its deletion failed: {error})"),
                        }
                    )));
                }
                abort_point(STAGE_CLONED);
                let plan = FinishSubsetPlan { park: true, ..plan };
                let plan_path = self.write_plan(&instance_id, &plan)?;
                let report = ops.finish(FinishTarget::Branch(&created.branch_id), &plan_path)?;
                check_report(&plan, &report)?;
                report
            }
            CloneSource::Fallback { reason } => {
                let Some(materializer) = request.fallback else {
                    return Err(SessionSubsetError::InvalidRequest(format!(
                        "{reason}, and the request has no closure materializer for the fallback"
                    )));
                };
                let root = self.state_dir.join("fallback").join(&instance_id);
                record.root = root.clone();
                record.preparation_path = PreparationPath::Fallback { reason };
                write_atomically(&record_path, &record)?;
                std::fs::create_dir(&root)
                    .map_err(|error| SessionSubsetError::io("create fallback instance", error))?;
                record.root = canonical(&root)?;
                write_atomically(&record_path, &record)?;
                let owned: Vec<SubsetRepository> = selected.iter().map(|r| (*r).clone()).collect();
                materializer
                    .materialize(&owned, &record.root)
                    .map_err(SessionSubsetError::Provider)?;
                abort_point(STAGE_CLONED);
                let report = match &self.ops {
                    // The same helper, in a plain directory: the fallback has
                    // no branch to run it inside.
                    Some(ops) => {
                        let plan_path = self.write_plan(&instance_id, &plan)?;
                        ops.finish(FinishTarget::Directory(&record.root), &plan_path)?
                    }
                    None => finish_subset(&record.root, &plan, |_, cache| {
                        Err(format!(
                            "no operations are composed to import cache artifact {} with",
                            cache.identity
                        ))
                    })?,
                };
                check_report(&plan, &report)?;
                report
            }
        };
        record.parked = report.parked.clone();
        record.parking_ms = Some(report.parking_ms);
        record.branch_path = Some(report.branch_path.clone());
        record.focus = focused.map(|(focus, _)| focus);
        abort_point(STAGE_PARKED);
        record.hidden_paths = self.hidden_paths(&baseline, &record, &selected, &excluded)?;
        abort_point(STAGE_VERIFIED);
        record.phase = InstancePhase::Published;
        write_atomically(&record_path, &record)?;
        drop(lock);
        Ok(PublishedSessionSubset { record })
    }

    /// Where an instance of `baseline` comes from: a branch of its snapshot,
    /// or the fallback with the reason (Q6). A baseline without a snapshot,
    /// one whose snapshot its provider no longer holds, and a store that
    /// composes no operations all fall back.
    fn clone_source(
        &self,
        baseline: &BaselineRecord,
    ) -> Result<CloneSource<'_>, SessionSubsetError> {
        let Some(ops) = &self.ops else {
            return Ok(CloneSource::Fallback {
                reason: NO_OPERATIONS.to_string(),
            });
        };
        let (Some(snapshot), Some(provider)) = (&baseline.snapshot, &baseline.provider) else {
            let reason = match (&baseline.fallback_reason, &baseline.image) {
                (Some(reason), _) => reason.clone(),
                (None, Some(_)) => format!(
                    "baseline {} was captured by the retired session-subset ZFS provider; it \
                     is replaced at its next preparation",
                    baseline.id
                ),
                (None, None) => format!("baseline {} has no copy-on-write snapshot", baseline.id),
            };
            return Ok(CloneSource::Fallback { reason });
        };
        if !ops.snapshot_held(snapshot)? {
            return Ok(CloneSource::Fallback {
                reason: format!(
                    "the {provider} snapshot {snapshot} of baseline {} is no longer held by its \
                     provider",
                    baseline.id
                ),
            });
        }
        Ok(CloneSource::Branch {
            ops: ops.as_ref(),
            snapshot: snapshot.clone(),
            provider: provider.clone(),
        })
    }

    fn write_plan(
        &self,
        instance_id: &str,
        plan: &FinishSubsetPlan,
    ) -> Result<PathBuf, SessionSubsetError> {
        let path = self.state_dir.join("plans").join(format!("{instance_id}.json"));
        write_atomically(&path, plan)?;
        Ok(path)
    }

    /// Prepare and publish the view of `request`, then start the session's
    /// first sandboxed command in it: `command` receives the published
    /// session root. The command starts only after parking, verification and
    /// publication, because hidden paths are applied by path when a
    /// sandboxed command starts and a path absent then is skipped.
    #[cfg(target_os = "linux")]
    pub async fn prepare_and_launch(
        &self,
        request: &SessionSubsetRequest<'_>,
        readable_paths: Vec<PathBuf>,
        network: sandbox_core::SessionNetwork,
        command: impl FnOnce(&Path) -> sandbox_core::SessionCommand,
    ) -> Result<(PublishedSessionSubset, sandbox_core::SandboxedChild), SessionSubsetError> {
        let view = self.prepare(request)?;
        let command = command(view.session_root());
        let child = view.launch_first_command(readable_paths, network, &command).await?;
        Ok((view, child))
    }

    /// Mark the instance of a torn-down session ended; cleanup removes it.
    pub fn end_session(&self, instance_id: &str) -> Result<(), SessionSubsetError> {
        check_id(instance_id)?;
        let path = self.instance_path(instance_id);
        let mut record: InstanceRecord = read_json(&path)?.ok_or_else(|| {
            SessionSubsetError::InvalidRequest(format!("no session instance {instance_id}"))
        })?;
        record.phase = InstancePhase::Ended;
        write_atomically(&path, &record)
    }

    /// Every instance record.
    pub fn instances(&self) -> Result<Vec<InstanceRecord>, SessionSubsetError> {
        let mut records = Vec::new();
        let dir = self.state_dir.join("instances");
        let entries = std::fs::read_dir(&dir)
            .map_err(|error| SessionSubsetError::io("list instances", error))?;
        for entry in entries {
            let path =
                entry.map_err(|error| SessionSubsetError::io("list instances", error))?.path();
            if path.extension().is_some_and(|e| e == "json") {
                if let Some(record) = read_json(&path)? {
                    records.push(record);
                }
            }
        }
        records.sort_by(|a: &InstanceRecord, b| a.id.cmp(&b.id));
        Ok(records)
    }

    /// Remove ended instances and instances whose preparation crashed before
    /// publication, then release each baseline of `retire` that no
    /// published or still-preparing instance references.
    ///
    /// Only what this store created is removed: instance clones (through
    /// the provider), fallback directories below the state directory, and
    /// baseline images. A clones cache or a `.repo/` object store is never
    /// pruned, moved or deleted.
    pub fn cleanup(&self, retire: &[String]) -> Result<CleanupReport, SessionSubsetError> {
        let mut report = CleanupReport::default();
        let mut referenced = BTreeSet::new();
        for record in self.instances()? {
            let discard = match record.phase {
                InstancePhase::Ended => true,
                InstancePhase::Published => false,
                // A preparation still holds its lock; a crashed one does not.
                InstancePhase::Preparing => self.try_lock_instance(&record.id)?.is_some(),
            };
            if !discard {
                referenced.insert(record.baseline_id.clone());
                continue;
            }
            self.destroy_instance(&record)?;
            report.removed_instances.push(record.id);
        }
        for id in retire {
            if referenced.contains(id) {
                report.kept_baselines.push(id.clone());
                continue;
            }
            let baseline = self.baseline(id)?;
            if let (Some(ops), Some(snapshot)) = (&self.ops, &baseline.snapshot) {
                ops.delete_snapshot(snapshot)?;
            }
            remove_file_if_present(&self.baseline_path(id))?;
            report.removed_baselines.push(id.clone());
        }
        Ok(report)
    }

    fn destroy_instance(&self, record: &InstanceRecord) -> Result<(), SessionSubsetError> {
        match &record.preparation_path {
            PreparationPath::Clone { .. } => {
                // `ah branch delete` of the instance's branch, by its id once
                // known, else by the name recorded before it was created. A
                // branch a session made inside the instance is an obligation
                // of its own and stays (D1). A record from before the
                // composition (a `handle`, no branch) names a clone the
                // snapshots daemon's lease reaper reclaims.
                let handle = record.branch_id.as_ref().or(record.branch.as_ref());
                if let Some(handle) = handle {
                    let ops = self.ops.as_ref().ok_or_else(|| {
                        SessionSubsetError::InvalidRequest(format!(
                            "instance {} is branch {handle}, and this store composes no \
                             operations to delete it with",
                            record.id
                        ))
                    })?;
                    ops.delete_branch(handle)?;
                }
            }
            PreparationPath::Fallback { .. } => {
                // Only a directory this store created below its own
                // `fallback/` directory, named by the instance id.
                let dir = self.state_dir.join("fallback").join(&record.id);
                match std::fs::remove_dir_all(&dir) {
                    Ok(()) => {}
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                    Err(error) => {
                        return Err(SessionSubsetError::io(
                            format!("remove {}", dir.display()),
                            error,
                        ));
                    }
                }
            }
        }
        remove_file_if_present(&self.instance_path(&record.id))?;
        remove_file_if_present(&self.state_dir.join("plans").join(format!("{}.json", record.id)))?;
        remove_file_if_present(
            &self.state_dir.join("instances").join(format!("{}.lock", record.id)),
        )
    }

    /// The hidden paths of a session: the parking directory always; on a
    /// hosted executor (`enforced`) also the baseline, the provider's private
    /// copies ([`SubsetOperations::hosted_private_paths`]: snapshot
    /// directories, the rest of the instance's own clone, other branches and
    /// control endpoints), this store's fallback instances, the executor's
    /// registered private paths ([`Self::with_private_paths`]) and the shared
    /// Git stores of every excluded repository that no selected repository
    /// also reads.
    ///
    /// The paths are those of the session root the launcher starts the
    /// session at (`record.root`: `launch_first_command` runs at the
    /// branch's `exec_path` until WA3c composes the launch through
    /// `ah branch exec`), plus the parking directories at `branch_path`,
    /// where the finishing helper saw the instance, when it differs.
    fn hidden_paths(
        &self,
        baseline: &BaselineRecord,
        record: &InstanceRecord,
        selected: &[&SubsetRepository],
        excluded: &[&SubsetRepository],
    ) -> Result<Vec<PathBuf>, SessionSubsetError> {
        let mut hidden = BTreeSet::new();
        let roots: BTreeSet<&Path> = std::iter::once(record.root.as_path())
            .chain(record.branch_path.as_deref())
            .collect();
        for root in &roots {
            if matches!(record.preparation_path, PreparationPath::Clone { .. }) {
                hidden.insert(parking_dir(root));
            }
            if record.focus.is_some() {
                hidden.insert(focus_parking_dir(root));
            }
        }
        if record.selection_isolation == SelectionIsolation::Enforced {
            hidden.insert(baseline.root.clone());
            if let (Some(ops), PreparationPath::Clone { provider }, Some(branch_id)) =
                (&self.ops, &record.preparation_path, &record.branch_id)
            {
                hidden.extend(ops.hosted_private_paths(
                    &baseline.root,
                    &CreatedBranch {
                        branch_id: branch_id.clone(),
                        exec_path: record.root.clone(),
                        provider: provider.clone(),
                        interpose_endpoint: record.interpose_endpoint.clone(),
                    },
                ));
            }
            hidden.insert(self.state_dir.join("fallback"));
            // Resolved now: a private directory may have been created (or
            // reached through a symbolic link) after the store was.
            hidden.extend(self.private_paths.iter().filter_map(|path| canonical(path).ok()));
            let stores = |repos: &[&SubsetRepository]| -> BTreeSet<PathBuf> {
                repos
                    .iter()
                    .filter_map(|repo| baseline.layouts.get(&repo.id))
                    .flat_map(|layout| layout.shared_store_paths(&record.root))
                    .collect()
            };
            let needed = stores(selected);
            hidden.extend(stores(excluded).into_iter().filter(|path| !needed.contains(path)));
        }
        // The session's own root is writable and stays reachable below a
        // hidden ancestor; hiding the root itself would hide the session.
        for root in &roots {
            hidden.remove(*root);
        }
        Ok(hidden.into_iter().collect())
    }

    fn baseline_path(&self, id: &str) -> PathBuf {
        self.state_dir.join("baselines").join(format!("{id}.json"))
    }

    fn instance_path(&self, id: &str) -> PathBuf {
        self.state_dir.join("instances").join(format!("{id}.json"))
    }

    fn lock_instance(&self, id: &str) -> Result<File, SessionSubsetError> {
        self.try_lock_instance(id)?.ok_or_else(|| {
            SessionSubsetError::InvalidRequest(format!("instance {id} is already being prepared"))
        })
    }

    fn try_lock_instance(&self, id: &str) -> Result<Option<File>, SessionSubsetError> {
        let path = self.state_dir.join("instances").join(format!("{id}.lock"));
        let file = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&path)
            .map_err(|error| SessionSubsetError::io(format!("open {}", path.display()), error))?;
        match file.try_lock() {
            Ok(()) => Ok(Some(file)),
            Err(std::fs::TryLockError::WouldBlock) => Ok(None),
            Err(std::fs::TryLockError::Error(error)) => Err(SessionSubsetError::io(
                format!("lock {}", path.display()),
                error,
            )),
        }
    }
}

/// The selected and excluded repositories of `baseline` for `selection`.
fn split_selection<'b>(
    baseline: &'b BaselineRecord,
    selection: &[String],
) -> Result<(Vec<&'b SubsetRepository>, Vec<&'b SubsetRepository>), SessionSubsetError> {
    let known: BTreeSet<&str> = baseline.repositories.iter().map(|r| r.id.as_str()).collect();
    let unknown: Vec<&String> =
        selection.iter().filter(|id| !known.contains(id.as_str())).collect();
    if !unknown.is_empty() {
        return Err(SessionSubsetError::InvalidRequest(format!(
            "baseline {} does not hold {unknown:?}",
            baseline.id
        )));
    }
    if selection.is_empty() {
        return Err(SessionSubsetError::InvalidRequest(
            "the selection is empty".to_string(),
        ));
    }
    Ok(baseline.repositories.iter().partition(|repo| selection.contains(&repo.id)))
}

/// Where an instance comes from ([`SessionSubsetStore::clone_source`]).
enum CloneSource<'a> {
    /// A branch of the baseline's snapshot.
    Branch {
        ops: &'a dyn SubsetOperations,
        snapshot: String,
        provider: String,
    },
    /// The closure-materialization fallback, and why.
    Fallback { reason: String },
}

/// The reason a store that composes no operations falls back.
const NO_OPERATIONS: &str = "this store composes no copy-on-write snapshot and branch \
     operations (no `ah` to run them with)";

/// The `--name` of instance `instance_id`'s branch: unique among live
/// branches (the instance id is unique on this host), one word, and not of a
/// branch id's shape (`specs/CLI/snapshot.md`, "Name").
fn instance_branch_name(instance_id: &str) -> String {
    format!("subset-{instance_id}")
}

/// Whether two provider names are the same provider.
fn same_provider(a: &str, b: &str) -> bool {
    a.eq_ignore_ascii_case(b)
}

/// The finishing helper's report must account for exactly what the plan
/// asked to park.
fn check_report(
    plan: &FinishSubsetPlan,
    report: &FinishSubsetReport,
) -> Result<(), SessionSubsetError> {
    let mut expected: Vec<String> = if plan.park {
        plan.excluded.iter().map(|repo| repo.id.clone()).collect()
    } else {
        Vec::new()
    };
    expected.sort();
    let mut parked = report.parked.clone();
    parked.sort();
    if parked != expected {
        return Err(SessionSubsetError::Verification(format!(
            "the finishing helper reports {parked:?} parked, but the plan parks {expected:?}"
        )));
    }
    if !report.branch_path.is_absolute() {
        return Err(SessionSubsetError::Verification(format!(
            "the finishing helper reports a relative branch path {}",
            report.branch_path.display()
        )));
    }
    Ok(())
}

/// Run the descriptor's build recipe in `root`.
fn run_recipe(
    root: &Path,
    descriptor: &WorkspaceStartingPointDescriptor,
) -> Result<(), SessionSubsetError> {
    let recipe = &descriptor.inputs.recipe;
    for command in &recipe.commands {
        let Some((program, args)) = command.split_first() else {
            continue;
        };
        let output = std::process::Command::new(program)
            .args(args)
            .current_dir(root)
            .envs(&recipe.environment)
            .reliable_output()
            .map_err(|error| SessionSubsetError::Recipe(format!("{command:?}: {error}")))?;
        if !output.status.success() {
            return Err(SessionSubsetError::Recipe(format!(
                "{command:?} exited with {}: {}",
                output.status,
                String::from_utf8_lossy(&output.stderr).trim()
            )));
        }
    }
    Ok(())
}

/// An id is one path component of safe characters: ids name record files.
fn check_id(id: &str) -> Result<(), SessionSubsetError> {
    let valid = !id.is_empty()
        && id != "."
        && id != ".."
        && id.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'));
    if valid {
        Ok(())
    } else {
        Err(SessionSubsetError::InvalidRequest(format!(
            "{id:?} is not a valid id"
        )))
    }
}

/// `text` with every character outside `[A-Za-z0-9_-]` replaced, so a
/// session id can prefix an instance id.
fn sanitize(text: &str) -> String {
    let cleaned: String = text
        .chars()
        .take(48)
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect();
    if cleaned.is_empty() {
        "session".to_string()
    } else {
        cleaned
    }
}

/// A suffix unique on this host: the process id and the time in
/// nanoseconds.
fn unique_suffix() -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!("{}{nanos}", std::process::id())
}

fn read_json<T: serde::de::DeserializeOwned>(path: &Path) -> Result<Option<T>, SessionSubsetError> {
    match std::fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .map(Some)
            .map_err(|error| SessionSubsetError::io(format!("parse {}", path.display()), error)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(SessionSubsetError::io(
            format!("read {}", path.display()),
            error,
        )),
    }
}

/// Write `value` beside `path`, flush it, then rename it over `path`.
fn write_atomically<T: Serialize>(path: &Path, value: &T) -> Result<(), SessionSubsetError> {
    use std::io::Write as _;
    let bytes = serde_json::to_vec_pretty(value)
        .map_err(|error| SessionSubsetError::io("encode record", error))?;
    let temporary = path.with_extension("json.tmp");
    let mut file = File::create(&temporary).map_err(|error| {
        SessionSubsetError::io(format!("create {}", temporary.display()), error)
    })?;
    file.write_all(&bytes)
        .and_then(|()| file.sync_all())
        .map_err(|error| SessionSubsetError::io(format!("write {}", temporary.display()), error))?;
    std::fs::rename(&temporary, path)
        .map_err(|error| SessionSubsetError::io(format!("publish {}", path.display()), error))
}

fn remove_file_if_present(path: &Path) -> Result<(), SessionSubsetError> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(SessionSubsetError::io(
            format!("remove {}", path.display()),
            error,
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Operations whose instances live inside a larger clone, as a ZFS
    /// clone of a whole dataset does. `allowed_mocks`: it answers only the
    /// path query `hidden_paths` makes; nothing is created. The real ZFS
    /// provider mounted its clones below `/tmp/ah-zfs-clones`, inside the
    /// session sandbox's private `/tmp`, so the end-to-end tests could not
    /// observe this hiding (NSP4 mutation m4); the daemon now mounts them
    /// below `ah_domain_types::ZFS_CLONE_MOUNT_ROOT`, and this test pins the
    /// hiding independently of where clones are mounted.
    struct NestedCloneOperations(PathBuf);

    impl SubsetOperations for NestedCloneOperations {
        fn capture(&self, _: &str, _: &Path) -> Capture {
            unreachable!()
        }
        fn snapshot_held(&self, _: &str) -> Result<bool, SessionSubsetError> {
            unreachable!()
        }
        fn create_branch(
            &self,
            _: &str,
            _: &str,
            _: &Path,
        ) -> Result<CreatedBranch, SessionSubsetError> {
            unreachable!()
        }
        fn finish(
            &self,
            _: FinishTarget<'_>,
            _: &Path,
        ) -> Result<FinishSubsetReport, SessionSubsetError> {
            unreachable!()
        }
        fn delete_branch(&self, _: &str) -> Result<(), SessionSubsetError> {
            unreachable!()
        }
        fn delete_snapshot(&self, _: &str) -> Result<(), SessionSubsetError> {
            unreachable!()
        }
        fn hosted_private_paths(&self, _: &Path, _: &CreatedBranch) -> Vec<PathBuf> {
            vec![self.0.clone()]
        }
    }

    /// NSP4: an enforced view hides the rest of its instance's clone and the
    /// store's registered private paths; a focus view hides neither; the
    /// session root below them stays reachable (it is not hidden itself).
    #[test]
    fn enforced_views_hide_the_rest_of_the_clone_and_private_paths() {
        let base = tempfile::TempDir::new().unwrap();
        let clone_root = base.path().join("clone");
        let root = clone_root.join("state/roots/b1");
        std::fs::create_dir_all(&root).unwrap();
        let private = base.path().join("preparer-state");
        std::fs::create_dir_all(&private).unwrap();
        let ops = Arc::new(NestedCloneOperations(clone_root.clone()));
        let store = SessionSubsetStore::new(base.path().join("views"), Some(ops))
            .unwrap()
            .with_private_paths([private.clone()]);
        let baseline = BaselineRecord {
            id: "b1".into(),
            cache_key: "k".into(),
            tenant: "t".into(),
            root: base.path().join("baseline"),
            repositories: Vec::new(),
            layouts: BTreeMap::new(),
            provider: Some("nested".into()),
            snapshot: Some("sp-1".into()),
            snapshot_native: None,
            fallback_reason: None,
            image: None,
        };
        let record = |isolation| InstanceRecord {
            id: "i".into(),
            session_id: "s".into(),
            baseline_id: "b1".into(),
            phase: InstancePhase::Preparing,
            root: root.clone(),
            branch: Some("subset-i".into()),
            branch_id: Some("branch-i".into()),
            interpose_endpoint: None,
            branch_path: Some(root.clone()),
            parking_ms: None,
            handle: None,
            selected: Vec::new(),
            parked: Vec::new(),
            selection_isolation: isolation,
            preparation_path: PreparationPath::Clone {
                provider: "nested".into(),
            },
            hidden_paths: Vec::new(),
            focus: None,
        };
        let enforced = store
            .hidden_paths(&baseline, &record(SelectionIsolation::Enforced), &[], &[])
            .unwrap();
        assert!(enforced.contains(&clone_root), "{enforced:?}");
        assert!(
            enforced.contains(&private.canonicalize().unwrap()),
            "{enforced:?}"
        );
        assert!(!enforced.contains(&root), "{enforced:?}");
        let focus = store
            .hidden_paths(&baseline, &record(SelectionIsolation::Focus), &[], &[])
            .unwrap();
        assert!(!focus.contains(&clone_root), "{focus:?}");
        assert!(
            !focus.contains(&private.canonicalize().unwrap()),
            "{focus:?}"
        );
    }

    #[test]
    fn ids_are_single_safe_components() {
        for bad in ["", ".", "..", "a/b", "a b", "a\0"] {
            assert!(check_id(bad).is_err(), "{bad:?}");
        }
        assert!(check_id("ws_01-a.b").is_ok());
        assert_eq!(sanitize("a/b c"), "a_b_c");
        assert_eq!(sanitize(""), "session");
    }
}
