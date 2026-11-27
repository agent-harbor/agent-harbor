// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Baselines, session instances, publication and cleanup.
//!
//! State lives in one directory ([`SessionSubsetStore`]):
//!
//! - `baselines/<id>.json`: a [`BaselineRecord`];
//! - `instances/<id>.json`: an [`InstanceRecord`], written as `preparing`
//!   (with the provider handle the clone will have) *before* the instance is
//!   created, rewritten as `published` only after parking and verification,
//!   and as `ended` at teardown;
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
use ah_execution_profiles::session_policy::{park_repository_at, parked_repositories, parking_dir};
use ah_process_output::ReliableOutput;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::SessionSubsetError;
use crate::abort_points::{STAGE_CLONED, STAGE_PARKED, STAGE_VERIFIED, abort_point};
use crate::focus::{
    ViewPathFocus, apply_focus, check_focus, focus_parking_dir, refuse_enforced, verify_focus,
};
use crate::isolation::{ExecutorPlacement, SelectionIsolation, decide_selection_isolation};
use crate::layout::{RepositoryLayout, TenantClonesCache, canonical, classify_repository};
use crate::provider::CowProvider;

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
    /// The provider's image handle, if captured.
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
    /// The session root.
    pub root: PathBuf,
    /// The provider handle (clone path), or `None` (fallback path).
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
    provider: Option<Arc<dyn CowProvider>>,
    tenant_cache: Option<TenantClonesCache>,
    /// Executor directories that may hold excluded repositories or what
    /// derives from them (a preparer's state, a materializer's cache):
    /// hidden from every `enforced` session.
    private_paths: Vec<PathBuf>,
}

impl SessionSubsetStore {
    /// A store in `state_dir` (created if missing) over `provider`; `None`
    /// is a provider without same-filesystem copy-on-write clones.
    pub fn new(
        state_dir: impl Into<PathBuf>,
        provider: Option<Arc<dyn CowProvider>>,
    ) -> Result<Self, SessionSubsetError> {
        let state_dir = state_dir.into();
        for sub in ["baselines", "instances", "fallback"] {
            std::fs::create_dir_all(state_dir.join(sub))
                .map_err(|error| SessionSubsetError::io(format!("create {sub} state"), error))?;
        }
        let state_dir = canonical(&state_dir)?;
        Ok(Self {
            state_dir,
            provider,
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
    /// workspace with the provider and record it as a baseline. The record is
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
        let (provider, image) = match &self.provider {
            Some(provider) => (
                Some(provider.name().to_string()),
                Some(provider.capture_baseline(&id, &root)?),
            ),
            None => (None, None),
        };
        let record = BaselineRecord {
            id: id.clone(),
            cache_key,
            tenant,
            root,
            repositories,
            layouts,
            provider,
            image,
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

        match (&self.provider, &baseline.image) {
            (Some(provider), Some(image)) => {
                record.handle = Some(provider.planned_instance_handle(image, &instance_id)?);
                record.preparation_path = PreparationPath::Clone {
                    provider: provider.name().to_string(),
                };
                write_atomically(&record_path, &record)?;
                let cloned = provider.clone_instance(image, &instance_id)?;
                record.root = canonical(&cloned.root)?;
                record.handle = Some(cloned.handle);
                write_atomically(&record_path, &record)?;
                abort_point(STAGE_CLONED);
                for repo in &excluded {
                    park_repository_at(&record.root, &repo.id, Path::new(&repo.path)).map_err(
                        |error| SessionSubsetError::io(format!("park {}", repo.id), error),
                    )?;
                }
                record.parked = excluded.iter().map(|r| r.id.clone()).collect();
                abort_point(STAGE_PARKED);
            }
            _ => {
                let reason = match &self.provider {
                    None => "the filesystem provider has no same-filesystem copy-on-write clones"
                        .to_string(),
                    Some(_) => format!("baseline {} has no copy-on-write image", baseline.id),
                };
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
                abort_point(STAGE_PARKED);
            }
        }

        if let Some((focus, path)) = &focused {
            // Before verification and publication, like parking: no command
            // of the session can start in the unfocused tree.
            apply_focus(&record.root, &record.root.join(path), focus)?;
            record.focus = Some(focus.clone());
        }
        verify_instance(&record.root, &selected, &excluded, &record.preparation_path)?;
        if let Some((focus, path)) = &focused {
            verify_focus(&record.root.join(path), focus)?;
        }
        record.hidden_paths = self.hidden_paths(&baseline, &record, &selected, &excluded)?;
        abort_point(STAGE_VERIFIED);
        record.phase = InstancePhase::Published;
        write_atomically(&record_path, &record)?;
        drop(lock);
        Ok(PublishedSessionSubset { record })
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
            if let (Some(provider), Some(image)) = (&self.provider, &baseline.image) {
                provider.release_baseline(image)?;
            }
            remove_file_if_present(&self.baseline_path(id))?;
            report.removed_baselines.push(id.clone());
        }
        Ok(report)
    }

    fn destroy_instance(&self, record: &InstanceRecord) -> Result<(), SessionSubsetError> {
        match &record.preparation_path {
            PreparationPath::Clone { .. } => {
                if let (Some(provider), Some(handle)) = (&self.provider, &record.handle) {
                    provider.destroy_instance(handle)?;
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
        remove_file_if_present(
            &self.state_dir.join("instances").join(format!("{}.lock", record.id)),
        )
    }

    /// The hidden paths of a session: the parking directory always; on a
    /// hosted executor (`enforced`) also the baseline, the provider's private
    /// copies (the rest of the instance's own clone included), this store's
    /// fallback instances, the executor's registered private paths
    /// ([`Self::with_private_paths`]) and the shared Git stores of every
    /// excluded repository that no selected repository also reads.
    fn hidden_paths(
        &self,
        baseline: &BaselineRecord,
        record: &InstanceRecord,
        selected: &[&SubsetRepository],
        excluded: &[&SubsetRepository],
    ) -> Result<Vec<PathBuf>, SessionSubsetError> {
        let mut hidden = BTreeSet::new();
        if matches!(record.preparation_path, PreparationPath::Clone { .. }) {
            hidden.insert(parking_dir(&record.root));
        }
        if record.focus.is_some() {
            hidden.insert(focus_parking_dir(&record.root));
        }
        if record.selection_isolation == SelectionIsolation::Enforced {
            hidden.insert(baseline.root.clone());
            if let (Some(provider), Some(image)) = (&self.provider, &baseline.image) {
                hidden.extend(provider.private_copy_paths(image));
                if matches!(record.preparation_path, PreparationPath::Clone { .. }) {
                    hidden.extend(provider.instance_private_paths(image, &record.root));
                }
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
        hidden.remove(&record.root);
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

/// Check the instance has the promised layout: each selected repository at
/// its path and commit, each excluded one absent from its path and, on the
/// clone path, parked.
fn verify_instance(
    root: &Path,
    selected: &[&SubsetRepository],
    excluded: &[&SubsetRepository],
    path: &PreparationPath,
) -> Result<(), SessionSubsetError> {
    verify_heads(root, selected.iter().copied())?;
    let parked =
        parked_repositories(root).map_err(|error| SessionSubsetError::io("list parked", error))?;
    for repo in excluded {
        if std::fs::symlink_metadata(root.join(&repo.path)).is_ok() {
            return Err(SessionSubsetError::Verification(format!(
                "excluded repository {} is still at {}",
                repo.id, repo.path
            )));
        }
        let should_be_parked = matches!(path, PreparationPath::Clone { .. });
        if should_be_parked != parked.contains(&repo.id) {
            return Err(SessionSubsetError::Verification(format!(
                "excluded repository {} is {}parked",
                repo.id,
                if should_be_parked { "not " } else { "" }
            )));
        }
    }
    Ok(())
}

/// Each repository is at its path and its `HEAD` is its commit.
fn verify_heads<'a>(
    root: &Path,
    repositories: impl Iterator<Item = &'a SubsetRepository>,
) -> Result<(), SessionSubsetError> {
    for repo in repositories {
        let dir = root.join(&repo.path);
        let output = std::process::Command::new("git")
            .arg("-C")
            .arg(&dir)
            .args(["rev-parse", "HEAD"])
            .reliable_output()
            .map_err(|error| {
                SessionSubsetError::io(format!("git rev-parse in {}", dir.display()), error)
            })?;
        let head = String::from_utf8_lossy(&output.stdout).trim().to_string();
        if !output.status.success() || head != repo.commit {
            return Err(SessionSubsetError::Verification(format!(
                "repository {} at {} is at {:?}, not {}: {}",
                repo.id,
                repo.path,
                head,
                repo.commit,
                String::from_utf8_lossy(&output.stderr).trim()
            )));
        }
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

    /// A provider whose instances live inside a larger clone, as a ZFS
    /// clone of a whole dataset does. `allowed_mocks`: it answers only the
    /// path queries `hidden_paths` makes; no clone is created. The real ZFS
    /// provider cannot place its clones outside the session sandbox's
    /// private `/tmp` (the daemon mounts them below `/tmp/ah-zfs-clones`),
    /// so the end-to-end tests cannot observe this hiding (NSP4 mutation
    /// m4); this test pins it independently of where clones are mounted.
    struct NestedCloneProvider(PathBuf);

    impl CowProvider for NestedCloneProvider {
        fn name(&self) -> &str {
            "nested"
        }
        fn capture_baseline(&self, _: &str, _: &Path) -> Result<Value, SessionSubsetError> {
            unreachable!()
        }
        fn planned_instance_handle(&self, _: &Value, _: &str) -> Result<Value, SessionSubsetError> {
            unreachable!()
        }
        fn clone_instance(
            &self,
            _: &Value,
            _: &str,
        ) -> Result<crate::ClonedInstance, SessionSubsetError> {
            unreachable!()
        }
        fn destroy_instance(&self, _: &Value) -> Result<(), SessionSubsetError> {
            unreachable!()
        }
        fn release_baseline(&self, _: &Value) -> Result<(), SessionSubsetError> {
            unreachable!()
        }
        fn private_copy_paths(&self, _: &Value) -> Vec<PathBuf> {
            Vec::new()
        }
        fn instance_private_paths(&self, _: &Value, _: &Path) -> Vec<PathBuf> {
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
        let provider = Arc::new(NestedCloneProvider(clone_root.clone()));
        let store = SessionSubsetStore::new(base.path().join("views"), Some(provider))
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
            image: Some(Value::Null),
        };
        let record = |isolation| InstanceRecord {
            id: "i".into(),
            session_id: "s".into(),
            baseline_id: "b1".into(),
            phase: InstancePhase::Preparing,
            root: root.clone(),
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
