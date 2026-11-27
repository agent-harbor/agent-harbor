// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Preparing a named starting point end to end, and keeping it current
//! (`specs/Named-Starting-Points.md` § "Preparation"; campaign milestone
//! NSP3).
//!
//! One preparation, under the updater lock of its [`UpdaterKey`]:
//!
//! 1. Resolve the definition to WA3's descriptor ([`crate::resolve`]) and
//!    stamp it ([`crate::stale`]). When the key's current [`Publication`]
//!    has the same stamp, tenant and backend identity, and its baseline,
//!    artifact record and backend artifact all exist, nothing is rebuilt
//!    ([`PreparationOutcome::Reused`]).
//! 2. Materialize the selection's closure through the definition's
//!    materializer into the key's baseline root (below the state directory,
//!    which must be on the copy-on-write provider's filesystem).
//! 3. `produce` through the declared cache backend from the materialized
//!    sources: one production over the selection for a whole-workspace
//!    backend; for a composable one, one per member, an unchanged member's
//!    artifact reused by its recorded inputs, then `combine`.
//! 4. Register the artifact records ([`ah_cache_algebra::records`]).
//! 5. Run the recipe in the baseline root and capture it with WA3's baseline
//!    mechanics ([`SessionSubsetStore::build_baseline`],
//!    [`SessionSubsetStore::publish_built_baseline`]).
//! 6. Publish: replace the key's publication record atomically, then record
//!    the preparation stamp. Until that rename, readers are served the
//!    previous publication, whose baseline stays until it is replaced and no
//!    session instance still uses it.
//!
//! The stages between 3 and 6 are abort points in test builds
//! ([`ah_session_subset::abort_points::PREPARATION_STAGES`]). A crash at any of
//! them leaves the previous publication in place and the stamp unrecorded,
//! so the next pass prepares again; `produce` is deterministic, so the
//! content a crashed attempt left in the backend is what the next attempt
//! records, and the next attempt discards the crashed attempt's unrecorded
//! baseline root before it materializes.
//!
//! State layout under the state directory (the production home of artifact
//! records and stamps on an executor; the spec gives the reason):
//!
//! - `locks/<key>.lock`: the updater lock of a key (an exclusive `flock`);
//! - `publications/<key>.json`: the key's [`Publication`];
//! - `artifacts/`: the artifact record store;
//! - `member-artifacts/<digest>.json`: a composable member's inputs → its
//!   artifact identity;
//! - `backends/<mode>/`: the shipped backends' stores;
//! - `stamps/<environment>/<reference>/`: the [`StampStore`];
//! - `subsets/`: the [`SessionSubsetStore`] state;
//! - `roots/<baseline id>/`: materialized baselines.

use std::collections::BTreeMap;
use std::fs::File;
use std::path::{Path, PathBuf};

use ah_cache_algebra::CacheBackend;
use ah_cache_algebra::digest::{canonical_hex, copy_tree};
use ah_cache_algebra::protocol::{
    Artifact, ArtifactPart, BackendDescription, CacheMode, CombineParams, CompatibleParams,
    ContractPaths, Member, ProduceParams, ProtocolError,
};
use ah_cache_algebra::records::{ArtifactRecord, RecordStore, RecordedBackend};
use ah_cache_algebra::reference::{BuildOutcome, BuildRequest, Builder, StoreBackend};
use ah_domain_types::workspace_starting_point::WorkspaceStartingPointDescriptor;
use ah_process_output::ReliableOutput;
use ah_project_materializer::ProjectMaterializerPreparer;
use ah_project_materializer::invocation::InvocationKey;
use ah_project_materializer::protocol::{PathSelection, Plan, ResolutionSnapshot, SourceSpec};
use ah_session_subset::abort_points::{
    STAGE_BEFORE_PUBLICATION, STAGE_BEFORE_RECORD, STAGE_PRODUCED, STAGE_RECORDED, abort_point,
};
use ah_session_subset::{SessionSubsetError, SessionSubsetStore};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::definition::{Selection, StartingPointDefinition, valid_id};
use crate::resolve::{PathFocus, PlanRequest, ResolveError, plan_request, resolve_definition};
use crate::stale::{PreparationStamp, StampStore, TrackedRefHeads, tracked_heads};

/// The reference a maintenance loop keeps current: every tracked ref of the
/// definition moves the one starting point it publishes.
pub const TRACKED_REFERENCE: &str = "tracked";

/// The toolchain entry preparation adds for the host platform, so an
/// artifact built on another OS or architecture has another identity.
pub const PLATFORM_TOOLCHAIN_KEY: &str = "ah.platform";

/// The configuration key under which `produce` receives a path subset the
/// layout holds of one repository (`{repository, keep}`): a session's
/// rebuild over a monorepo path subset (`specs/Named-Starting-Points.md`
/// § "Monorepo path subsets (NSP6)").
pub const PATHS_CONFIGURATION_KEY: &str = "ah.paths";

/// Whose update a preparation is: one updater at a time per key
/// ([Session Starting Points](../../specs/Session-Starting-Points.md)
/// § "Tracked Branch Maintenance": "Only one updater may own a (project,
/// execution-environment, ref) at a time"), generalised from a repository to
/// a starting point.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct UpdaterKey {
    /// The workspace (`ws_<ULID>`).
    pub workspace: String,
    /// The starting point's name.
    pub starting_point: String,
    /// The execution environment the baseline is prepared for.
    pub environment: String,
    /// The ref: [`TRACKED_REFERENCE`] for tracked-ref maintenance.
    pub reference: String,
}

impl UpdaterKey {
    /// A checked key: every part is an identifier that names files safely.
    pub fn new(
        workspace: &str,
        starting_point: &str,
        environment: &str,
        reference: &str,
    ) -> Result<Self, PrepareError> {
        if !crate::definition::valid_workspace_id(workspace) {
            return Err(PrepareError::Invalid(format!(
                "workspace {workspace:?} is not a ws_<ULID> identity"
            )));
        }
        for (what, value) in [
            ("starting point", starting_point),
            ("environment", environment),
            ("reference", reference),
        ] {
            if !valid_id(value) {
                return Err(PrepareError::Invalid(format!(
                    "the {what} {value:?} is not an identifier"
                )));
            }
        }
        Ok(Self {
            workspace: workspace.to_string(),
            starting_point: starting_point.to_string(),
            environment: environment.to_string(),
            reference: reference.to_string(),
        })
    }

    /// The key's file name: a digest, so no part can reach outside the
    /// state directory and two keys never share a file.
    pub(crate) fn digest(&self) -> String {
        let hex = canonical_hex(self).unwrap_or_default();
        format!("k{}", &hex[..32.min(hex.len())])
    }
}

/// A published starting point: what sessions of its key start from.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Publication {
    /// Whose publication it is.
    pub key: UpdaterKey,
    /// The tenant it was prepared for.
    pub tenant: String,
    /// The WA3 baseline sessions start from.
    pub baseline_id: String,
    /// The descriptor's cache key.
    pub cache_key: String,
    /// The repositories the baseline holds (the selection's closure).
    pub closure: Vec<String>,
    /// The cache artifact's identity.
    pub artifact: String,
    /// For a composable backend, each member's artifact; empty otherwise.
    pub member_artifacts: BTreeMap<String, String>,
    /// The backend that produced it.
    pub backend: RecordedBackend,
    /// What it was prepared from.
    pub stamp: PreparationStamp,
    /// The resolution snapshot the baseline was materialized from: a
    /// contracted session's rebuild materializes its remaining selection
    /// from it ([`crate::contraction`]). Absent in a publication written
    /// before NSP4.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot_id: Option<String>,
    /// The descriptor the baseline was prepared from, whose restriction to a
    /// remaining selection a contracted rebuild prepares. Absent in a
    /// publication written before NSP4.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub descriptor: Option<Box<WorkspaceStartingPointDescriptor>>,
    /// The focus of a definition that selects path prefixes of a monorepo
    /// (NSP-AREQ11: focus-only): its sessions are focused on them by default
    /// ([`crate::contraction::plan_contraction`]). The baseline holds the
    /// whole repository. Absent for every other selection.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub focus: Option<PathFocus>,
}

/// What a preparation did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PreparationOutcome {
    /// A new publication replaced the previous one.
    Prepared(Publication),
    /// The current publication already matches; nothing was rebuilt.
    Reused(Publication),
    /// Another updater holds the key; it was not built here. `serving` is
    /// the publication sessions are served meanwhile (the previous valid
    /// one), if any.
    InFlight {
        /// The current publication.
        serving: Option<Publication>,
    },
}

impl PreparationOutcome {
    /// The publication sessions start from after this outcome.
    pub fn publication(&self) -> Option<&Publication> {
        match self {
            Self::Prepared(publication) | Self::Reused(publication) => Some(publication),
            Self::InFlight { serving } => serving.as_ref(),
        }
    }
}

/// What a second updater does while the key is held.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WhenBusy {
    /// Return at once with the previous publication.
    ServePrevious,
    /// Wait for the holder, then prepare (normally finding its result).
    Wait,
}

/// Why a preparation failed. Nothing is published by a failed preparation.
#[derive(Debug, thiserror::Error)]
pub enum PrepareError {
    /// A malformed key or request.
    #[error("invalid preparation request: {0}")]
    Invalid(String),
    /// The definition came from a layer whose recipes are not run.
    #[error(
        "starting point {name}: its definition comes from an untrusted configuration layer \
         ({scope}), so its recipe is not run; define it in the DB workspace layer or in the \
         workspace file at the enrolled revision"
    )]
    UntrustedRecipe {
        /// The starting point.
        name: String,
        /// The layer's scope tag.
        scope: String,
    },
    /// The definition names another materializer than the preparer runs.
    #[error("starting point {name} names materializer {wanted}, but the preparer runs {running}")]
    MaterializerMismatch {
        /// The starting point.
        name: String,
        /// What the definition names.
        wanted: String,
        /// What the preparer runs.
        running: String,
    },
    /// Resolution failed.
    #[error("resolve: {0}")]
    Resolve(#[from] ResolveError),
    /// The materializer failed.
    #[error("materialize: {0}")]
    Materialize(#[from] ah_project_materializer::ProjectMaterializerError),
    /// The cache backend failed or broke its contract.
    #[error("cache backend: {0}")]
    Backend(String),
    /// Recording an artifact failed.
    #[error("artifact record: {0}")]
    Record(#[from] ah_cache_algebra::records::RecordError),
    /// WA3's baseline mechanics failed.
    #[error("baseline: {0}")]
    Baseline(#[from] SessionSubsetError),
    /// Reading tracked-ref heads failed.
    #[error("tracked refs: {0}")]
    Heads(String),
    /// A contracted session cannot be prepared as its contraction record
    /// says (`specs/Named-Starting-Points.md` § "A contracted session").
    #[error("contraction: {0}")]
    Contraction(String),
    /// A state file could not be read or written.
    #[error("{context}: {error}")]
    Io {
        /// What was being done.
        context: String,
        /// The error.
        error: String,
    },
}

/// A selection's plan request and the materializer's plan of its
/// dependency closure ([`Preparer::plan_selection`]).
#[derive(Clone, Debug)]
pub(crate) struct PlannedSelection {
    /// The plan request the selection maps to.
    pub(crate) request: PlanRequest,
    /// The materializer's plan: the closure, with each repository's
    /// `depends_on` edges.
    pub(crate) plan: Plan,
}

impl PlannedSelection {
    /// The closure's repository ids, sorted.
    pub(crate) fn closure(&self) -> Vec<String> {
        let mut closure: Vec<String> =
            self.plan.repositories.iter().map(|repo| repo.id.clone()).collect();
        closure.sort();
        closure
    }
}

pub(crate) fn io_error(context: impl Into<String>, error: impl std::fmt::Display) -> PrepareError {
    PrepareError::Io {
        context: context.into(),
        error: error.to_string(),
    }
}

impl From<ProtocolError> for PrepareError {
    fn from(error: ProtocolError) -> Self {
        PrepareError::Backend(error.to_string())
    }
}

/// The state directory of an executor's named starting points.
#[derive(Clone, Debug)]
pub struct PreparationState {
    root: PathBuf,
}

/// The name of the session-subset state directory under a preparer's state.
const SUBSETS_DIR: &str = "subsets";

impl PreparationState {
    /// The state under `root` (created if missing). `root` must be on the
    /// filesystem the copy-on-write provider captures baselines from.
    pub fn open(root: impl Into<PathBuf>) -> Result<Self, PrepareError> {
        let root = root.into();
        // The session-subset state was kept in `views/` before the WA3b
        // rename ("session subset" became "session subset"); a preparer's
        // existing state moves to `subsets/` once, with its content.
        let (old_subsets, subsets) = (root.join("views"), root.join(SUBSETS_DIR));
        if old_subsets.is_dir() && !subsets.exists() {
            std::fs::rename(&old_subsets, &subsets).map_err(|error| {
                io_error(
                    format!("move {} to {}", old_subsets.display(), subsets.display()),
                    error,
                )
            })?;
        }
        for sub in [
            "locks",
            "publications",
            "artifacts",
            "member-artifacts",
            "backends",
            "stamps",
            SUBSETS_DIR,
            "roots",
        ] {
            std::fs::create_dir_all(root.join(sub))
                .map_err(|error| io_error(format!("create {}", root.join(sub).display()), error))?;
        }
        let root = std::fs::canonicalize(&root)
            .map_err(|error| io_error(format!("resolve {}", root.display()), error))?;
        Ok(Self { root })
    }

    /// The state directory.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The artifact record store.
    pub fn records(&self) -> Result<RecordStore, PrepareError> {
        Ok(RecordStore::open(self.root.join("artifacts"))?)
    }

    /// The session-subset state directory (for [`SessionSubsetStore::new`]).
    pub fn subsets_dir(&self) -> PathBuf {
        self.root.join(SUBSETS_DIR)
    }

    /// The store directory of the shipped backend of `mode`.
    pub fn backend_store(&self, mode: CacheMode) -> PathBuf {
        self.root.join("backends").join(match mode {
            CacheMode::WholeWorkspace => "whole-workspace",
            CacheMode::Composable => "composable",
        })
    }

    /// The store directory of the registered backend `id` of `mode`
    /// (`backends/registered/<id>/<mode>`, apart from the shipped backends'
    /// `backends/<mode>`).
    pub fn registered_backend_store(&self, id: &str, mode: CacheMode) -> PathBuf {
        self.root.join("backends").join("registered").join(id).join(mode.as_str())
    }

    /// The directory holding materialized baselines.
    pub fn roots_dir(&self) -> PathBuf {
        self.root.join("roots")
    }

    /// The stamps recorded for `key`'s environment and reference.
    pub fn stamps(&self, key: &UpdaterKey) -> StampStore {
        StampStore::new(self.root.join("stamps").join(&key.environment).join(&key.reference))
    }

    /// `key`'s current publication, if any.
    pub fn publication(&self, key: &UpdaterKey) -> Result<Option<Publication>, PrepareError> {
        let path = self.publication_path(key);
        match std::fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .map(Some)
                .map_err(|error| io_error(format!("read {}", path.display()), error)),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(io_error(format!("read {}", path.display()), error)),
        }
    }

    fn publication_path(&self, key: &UpdaterKey) -> PathBuf {
        self.root.join("publications").join(format!("{}.json", key.digest()))
    }

    /// Replace `key`'s publication: written beside, synced, then renamed
    /// over the record, so a reader sees the previous or the new one whole.
    pub(crate) fn publish(&self, publication: &Publication) -> Result<(), PrepareError> {
        write_json_atomically(&self.publication_path(&publication.key), publication)
    }

    fn lock_path(&self, key: &UpdaterKey) -> PathBuf {
        self.root.join("locks").join(format!("{}.lock", key.digest()))
    }

    /// Take `key`'s updater lock: `None` when another updater holds it and
    /// `wait` is false. Released when the returned guard is dropped (or the
    /// process dies).
    pub fn lock(&self, key: &UpdaterKey, wait: bool) -> Result<Option<UpdaterLock>, PrepareError> {
        let path = self.lock_path(key);
        let file = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&path)
            .map_err(|error| io_error(format!("open {}", path.display()), error))?;
        if wait {
            file.lock()
                .map_err(|error| io_error(format!("lock {}", path.display()), error))?;
            return Ok(Some(UpdaterLock { _file: file }));
        }
        match file.try_lock() {
            Ok(()) => Ok(Some(UpdaterLock { _file: file })),
            Err(std::fs::TryLockError::WouldBlock) => Ok(None),
            Err(std::fs::TryLockError::Error(error)) => {
                Err(io_error(format!("lock {}", path.display()), error))
            }
        }
    }

    fn member_index_path(&self, digest: &str) -> PathBuf {
        self.root.join("member-artifacts").join(format!("{digest}.json"))
    }
}

/// A held updater lock.
#[derive(Debug)]
pub struct UpdaterLock {
    _file: File,
}

fn write_json_atomically<T: Serialize>(path: &Path, value: &T) -> Result<(), PrepareError> {
    let dir = path.parent().unwrap_or(Path::new("."));
    let mut text = serde_json::to_vec_pretty(value)
        .map_err(|error| io_error(format!("encode {}", path.display()), error))?;
    text.push(b'\n');
    let staged = tempfile::NamedTempFile::new_in(dir)
        .map_err(|error| io_error(format!("stage {}", path.display()), error))?;
    std::fs::write(staged.path(), &text)
        .map_err(|error| io_error(format!("write {}", staged.path().display()), error))?;
    staged
        .as_file()
        .sync_all()
        .map_err(|error| io_error(format!("sync {}", staged.path().display()), error))?;
    staged
        .persist(path)
        .map_err(|error| io_error(format!("publish {}", path.display()), error.error))?;
    Ok(())
}

/// The shipped backend for `mode`, over its store in `state`: the
/// whole-workspace default ([`StoreBackend::default_backend`], the recipe run
/// over the exact selection) or the composable reference backend building
/// each repository with the recipe ([`RepositoryRecipeBuilder`]).
pub fn shipped_backend(
    state: &PreparationState,
    mode: CacheMode,
) -> Result<StoreBackend, PrepareError> {
    shipped_backend_at(&state.backend_store(mode), mode)
}

/// The backend a definition declares (`cache.backend`), over its store in
/// `state`: the backend registered under that id in `registry`, or, when the
/// definition declares none, the shipped backend of its mode
/// ([`shipped_backend`]). An id the registry does not hold is refused with
/// the registered ids. Nothing here names a backend of another project: a
/// program that registers none runs every definition on the shipped ones.
pub fn select_backend(
    registry: &ah_cache_algebra::registry::BackendRegistry,
    definition: &StartingPointDefinition,
    state: &PreparationState,
) -> Result<Box<dyn CacheBackend>, PrepareError> {
    let mode = definition.cache_mode;
    let Some(id) = definition.cache_backend.as_deref() else {
        return Ok(Box::new(shipped_backend(state, mode)?));
    };
    let factory = registry.factory(id).map_err(|error| {
        PrepareError::Invalid(format!("starting point {}: {error}", definition.name))
    })?;
    Ok(factory.open(&state.registered_backend_store(id, mode), mode)?)
}

/// The shipped backend of `mode` over the store directory `store`.
pub fn shipped_backend_at(store: &Path, mode: CacheMode) -> Result<StoreBackend, PrepareError> {
    let store = store.to_path_buf();
    Ok(match mode {
        CacheMode::WholeWorkspace => StoreBackend::default_backend(store)?,
        CacheMode::Composable => {
            StoreBackend::composable(store, Box::new(RepositoryRecipeBuilder))?
        }
    })
}

/// The composable reference backend's production builder: each repository
/// of the selection is built on its own, by the recipe, in a workspace that
/// holds only that repository at its layout path (so the same recipe that
/// builds the whole workspace builds one repository), and its outputs are
/// that repository's directory after the build (`outputs/<repository id>/`,
/// without `.git`). Each repository is built with the configuration it was
/// given; the builder resolves nothing of its own.
#[derive(Clone, Debug, Default)]
pub struct RepositoryRecipeBuilder;

/// A recipe as the backend configuration carries it: the commands (each an
/// argv) and the environment they run with.
type Recipe = (Vec<Vec<String>>, BTreeMap<String, String>);

impl RepositoryRecipeBuilder {
    fn recipe(configuration: &Map<String, Value>) -> Result<Recipe, String> {
        let commands = match configuration.get("commands") {
            None => Vec::new(),
            Some(commands) => serde_json::from_value(commands.clone()).map_err(|error| {
                format!("configuration.commands is not a list of argv: {error}")
            })?,
        };
        let environment = match configuration.get("environment") {
            None => BTreeMap::new(),
            Some(environment) => serde_json::from_value(environment.clone()).map_err(|error| {
                format!("configuration.environment is not a string map: {error}")
            })?,
        };
        Ok((commands, environment))
    }
}

impl Builder for RepositoryRecipeBuilder {
    fn id(&self) -> String {
        "recipe-per-repository@1".to_string()
    }

    fn build(&self, request: &BuildRequest<'_>, outputs: &Path) -> Result<BuildOutcome, String> {
        let (commands, environment) = Self::recipe(request.configuration)?;
        for (id, member) in request.members {
            let workspace = request.scratch.join(id);
            let source = request.workspace_root.join(&member.path);
            let copy = workspace.join(&member.path);
            copy_tree(&source, &copy, &[".git"])
                .map_err(|error| format!("{}: {error}", source.display()))?;
            for argv in &commands {
                let Some((program, args)) = argv.split_first() else {
                    return Err("configuration.commands holds an empty argv".to_string());
                };
                let output = std::process::Command::new(program)
                    .args(args)
                    .current_dir(&workspace)
                    .envs(&environment)
                    .reliable_output()
                    .map_err(|error| format!("cannot run {program}: {error}"))?;
                if !output.status.success() {
                    return Err(format!(
                        "{argv:?} failed for {id} ({}): {}",
                        output.status,
                        String::from_utf8_lossy(&output.stderr).trim()
                    ));
                }
            }
            copy_tree(&copy, &outputs.join(id), &[".git"])
                .map_err(|error| format!("{}: {error}", copy.display()))?;
        }
        Ok(BuildOutcome {
            configurations: request
                .members
                .keys()
                .map(|id| (id.clone(), request.configuration.clone()))
                .collect(),
        })
    }
}

/// One preparation's inputs.
pub struct PreparationRequest<'a> {
    /// The definition.
    pub definition: &'a StartingPointDefinition,
    /// Whether its layer is trusted to have its recipe run
    /// ([`crate::catalog::DefinitionOrigin::trusted`]).
    pub trusted: bool,
    /// The layer's scope tag, for the refusal message.
    pub origin_scope: &'a str,
    /// The execution environment.
    pub environment: &'a str,
    /// The ref ([`TRACKED_REFERENCE`] for maintenance).
    pub reference: &'a str,
    /// Where tracked-ref heads are read.
    pub heads: &'a dyn TrackedRefHeads,
}

/// Prepares the named starting points of one tenant on one executor.
pub struct Preparer {
    pub(crate) state: PreparationState,
    pub(crate) materializer: ProjectMaterializerPreparer,
    pub(crate) backend: Box<dyn CacheBackend>,
    pub(crate) views: SessionSubsetStore,
    pub(crate) tenant: String,
    pub(crate) session_backends: Option<Box<dyn SessionCacheBackends>>,
}

/// Opens a backend over a session's own cache store
/// (`<session-root>/.ah-cache/`), into which a session's cache artifact is
/// imported (`specs/Named-Starting-Points.md` § "A contracted session").
/// It must be the same backend (name, version, mode) as the preparer's.
pub trait SessionCacheBackends: Send + Sync {
    /// A backend over the store directory `store` (created, empty).
    fn open(&self, store: &Path) -> Result<Box<dyn CacheBackend>, PrepareError>;
}

/// The shipped backends ([`shipped_backend_at`]) of one mode.
#[derive(Clone, Copy, Debug)]
pub struct ShippedSessionBackends(pub CacheMode);

impl SessionCacheBackends for ShippedSessionBackends {
    fn open(&self, store: &Path) -> Result<Box<dyn CacheBackend>, PrepareError> {
        Ok(Box::new(shipped_backend_at(store, self.0)?))
    }
}

impl Preparer {
    /// A preparer for `tenant` over `state`, materializing with
    /// `materializer`, producing with `backend` and publishing baselines in
    /// `views` (whose state directory is normally [`PreparationState::subsets_dir`]).
    ///
    /// The preparation state directory and the materializer's cache and
    /// state are registered with `views` as private paths, hidden from every
    /// hosted (`enforced`) session: they hold every repository of the
    /// workspace and everything built from them. A session's cache store is
    /// opened with the shipped backend of the backend's mode
    /// ([`Self::with_session_backends`] replaces it for a backend from
    /// another project).
    pub fn new(
        state: PreparationState,
        materializer: ProjectMaterializerPreparer,
        backend: Box<dyn CacheBackend>,
        views: SessionSubsetStore,
        tenant: impl Into<String>,
    ) -> Self {
        let dirs = materializer.dirs().clone();
        let views =
            views.with_private_paths([state.root().to_path_buf(), dirs.cache_dir, dirs.state_dir]);
        Self {
            state,
            materializer,
            backend,
            views,
            tenant: tenant.into(),
            session_backends: None,
        }
    }

    /// Open sessions' cache stores with `backends` instead of the shipped
    /// backend of the preparer's mode.
    pub fn with_session_backends(mut self, backends: Box<dyn SessionCacheBackends>) -> Self {
        self.session_backends = Some(backends);
        self
    }

    /// The tenant it prepares for.
    pub fn tenant(&self) -> &str {
        &self.tenant
    }

    /// The state.
    pub fn state(&self) -> &PreparationState {
        &self.state
    }

    /// The session-subset store baselines are published in.
    pub fn views(&self) -> &SessionSubsetStore {
        &self.views
    }

    /// The backend.
    pub fn backend(&self) -> &dyn CacheBackend {
        self.backend.as_ref()
    }

    /// One pass of tracked-ref maintenance for `request`: take the key's
    /// updater lock (`when_busy` decides what a second updater does), resolve
    /// the workspace `source` again (picking up every moved tracked ref), and
    /// prepare when the stamp changed. A pass whose key is held returns the
    /// previous publication without building or fetching anything.
    pub async fn maintain(
        &self,
        request: &PreparationRequest<'_>,
        source: &SourceSpec,
        when_busy: WhenBusy,
    ) -> Result<PreparationOutcome, PrepareError> {
        let key = self.key(request)?;
        // Before the workspace source is resolved: resolving fetches.
        self.admit(request)?;
        let Some(lock) = self.state.lock(&key, when_busy == WhenBusy::Wait)? else {
            return Ok(PreparationOutcome::InFlight {
                serving: self.state.publication(&key)?,
            });
        };
        let snapshot = self.materializer.resolve(source).await?;
        let outcome = self.prepare_locked(&key, request, &snapshot).await;
        drop(lock);
        outcome
    }

    /// Prepare `request` from `snapshot` (see the module documentation).
    pub async fn prepare(
        &self,
        request: &PreparationRequest<'_>,
        snapshot: &ResolutionSnapshot,
        when_busy: WhenBusy,
    ) -> Result<PreparationOutcome, PrepareError> {
        let key = self.key(request)?;
        self.admit(request)?;
        let Some(lock) = self.state.lock(&key, when_busy == WhenBusy::Wait)? else {
            return Ok(PreparationOutcome::InFlight {
                serving: self.state.publication(&key)?,
            });
        };
        let outcome = self.prepare_locked(&key, request, snapshot).await;
        drop(lock);
        outcome
    }

    fn key(&self, request: &PreparationRequest<'_>) -> Result<UpdaterKey, PrepareError> {
        UpdaterKey::new(
            &request.definition.workspace,
            &request.definition.name,
            request.environment,
            request.reference,
        )
    }

    /// Refuse a request this preparer must not run at all, before anything
    /// is locked, fetched, materialized or run.
    fn admit(&self, request: &PreparationRequest<'_>) -> Result<(), PrepareError> {
        let definition = request.definition;
        // The safe answer to the open trust question (issues/2026-11-17-the-
        // starting-point-catalog-takes-definitions-from-a-workspace-file-
        // layer-of-any-trust-tier.org): a definition from an untrusted layer
        // never has its recipe run.
        if !request.trusted && !definition.recipe.commands.is_empty() {
            return Err(PrepareError::UntrustedRecipe {
                name: definition.name.clone(),
                scope: request.origin_scope.to_string(),
            });
        }
        let running = &self.materializer.client().descriptor().id;
        if &definition.materializer != running {
            return Err(PrepareError::MaterializerMismatch {
                name: definition.name.clone(),
                wanted: definition.materializer.clone(),
                running: running.clone(),
            });
        }
        Ok(())
    }

    async fn prepare_locked(
        &self,
        key: &UpdaterKey,
        request: &PreparationRequest<'_>,
        snapshot: &ResolutionSnapshot,
    ) -> Result<PreparationOutcome, PrepareError> {
        let definition = request.definition;
        let described = self.backend.describe()?;
        if let Some(declared) = definition
            .cache_backend
            .as_ref()
            .filter(|declared| **declared != described.name)
        {
            return Err(PrepareError::Invalid(format!(
                "starting point {} declares the cache backend {declared}, but the preparer runs {}",
                definition.name, described.name
            )));
        }
        if described.mode != definition.cache_mode {
            return Err(PrepareError::Invalid(format!(
                "starting point {} declares {} caches, but the backend {} is {}",
                definition.name,
                definition.cache_mode.as_str(),
                described.name,
                described.mode.as_str()
            )));
        }
        let backend_record = RecordedBackend {
            name: described.name.clone(),
            version: described.version.clone(),
            mode: described.mode,
        };

        let resolution =
            resolve_definition(definition, &self.materializer, snapshot, &self.tenant).await?;
        let heads = tracked_heads(&resolution, request.heads).map_err(PrepareError::Heads)?;
        let stamp = PreparationStamp::of(&resolution, heads);

        let previous = self.state.publication(key)?;
        if let Some(previous) = &previous {
            if previous.stamp == stamp
                && previous.tenant == self.tenant
                && previous.backend == backend_record
                && self.publication_intact(previous)?
            {
                // A replaced baseline a session still used when it was
                // replaced is retried here.
                self.retire_replaced(key, &previous.baseline_id)?;
                return Ok(PreparationOutcome::Reused(previous.clone()));
            }
        }

        let descriptor = &resolution.descriptor;
        let baseline_id = baseline_id(key, &descriptor.cache_key(), &backend_record)?;
        let root = self.state.roots_dir().join(&baseline_id);
        let built_before = self.views.has_baseline(&baseline_id)?;
        if !built_before {
            self.discard_unrecorded_roots(key)?;
            self.materialize(&definition.selection, snapshot, &root).await?;
        }

        // Produce from the materialized sources, before the recipe writes
        // into the root: `produce` is deterministic only over its inputs.
        let (artifact, member_artifacts) =
            self.produce(descriptor, &described, &root, None).await?;
        abort_point(STAGE_PRODUCED);
        let artifact = self.complete(artifact, &described, descriptor)?;
        abort_point(STAGE_BEFORE_RECORD);
        self.register(&definition.name, &described, &artifact)?;
        abort_point(STAGE_RECORDED);

        if !built_before {
            let built = self.views.build_baseline(&baseline_id, descriptor, &root)?;
            self.views.publish_built_baseline(built)?;
        }
        abort_point(STAGE_BEFORE_PUBLICATION);

        let publication = Publication {
            key: key.clone(),
            tenant: self.tenant.clone(),
            baseline_id,
            cache_key: descriptor.cache_key(),
            closure: descriptor.inputs.closure.clone(),
            artifact: artifact.identity.clone(),
            member_artifacts,
            backend: backend_record,
            stamp,
            snapshot_id: Some(snapshot.id.clone()),
            descriptor: Some(Box::new(descriptor.clone())),
            focus: resolution.focus.clone(),
        };
        self.state.publish(&publication)?;
        self.state
            .stamps(key)
            .record(&key.workspace, &key.starting_point, &publication.stamp)
            .map_err(|error| io_error("record the preparation stamp", error))?;
        self.retire_replaced(key, &publication.baseline_id)?;
        Ok(PreparationOutcome::Prepared(publication))
    }

    /// Whether `publication`'s baseline, artifact record and backend
    /// artifact all still exist.
    fn publication_intact(&self, publication: &Publication) -> Result<bool, PrepareError> {
        if !self.views.has_baseline(&publication.baseline_id)? {
            return Ok(false);
        }
        if self.state.records()?.get(&publication.artifact)?.is_none() {
            return Ok(false);
        }
        Ok(self.backend_holds(&publication.artifact))
    }

    /// Whether the backend knows `identity` (`compatible` of an artifact
    /// with itself answers for any artifact it holds, and refuses one it does
    /// not with `unknown-artifact`).
    pub(crate) fn backend_holds(&self, identity: &str) -> bool {
        self.backend
            .compatible(CompatibleParams {
                left: identity.to_string(),
                right: identity.to_string(),
            })
            .is_ok_and(|answer| answer.compatible)
    }

    /// Plan `selection`'s dependency closure from `snapshot` without
    /// materializing anything: the plan request the selection maps to, and
    /// the materializer's answer. A caller that must refuse a closure wider
    /// than it asked for checks it here, before
    /// [`materialize_planned`](Self::materialize_planned) writes anything.
    pub(crate) async fn plan_selection(
        &self,
        selection: &Selection,
        snapshot: &ResolutionSnapshot,
    ) -> Result<PlannedSelection, PrepareError> {
        self.plan_selection_with_paths(selection, snapshot, None).await
    }

    /// [`plan_selection`](Self::plan_selection), with the path selection
    /// `paths` (of one repository of the selection) in place of the one the
    /// selection maps to: the plan then answers it with its build inputs.
    pub(crate) async fn plan_selection_with_paths(
        &self,
        selection: &Selection,
        snapshot: &ResolutionSnapshot,
        paths: Option<PathSelection>,
    ) -> Result<PlannedSelection, PrepareError> {
        let catalog = self.materializer.plan(snapshot, &[], None).await?.plan;
        let mut request = plan_request(selection, &catalog)?;
        if paths.is_some() {
            request.paths = paths;
        }
        let planned = self
            .materializer
            .plan_with_paths(
                snapshot,
                &request.projects,
                request.repositories.as_deref(),
                request.paths.as_ref(),
            )
            .await?;
        Ok(PlannedSelection {
            request,
            plan: planned.plan,
        })
    }

    /// Materialize a planned selection from `snapshot` (the snapshot it was
    /// planned from) into `root`; returns the closure's repository ids,
    /// sorted.
    pub(crate) async fn materialize_planned(
        &self,
        planned: &PlannedSelection,
        snapshot: &ResolutionSnapshot,
        root: &Path,
    ) -> Result<Vec<String>, PrepareError> {
        let request = &planned.request;
        let authorized = self.materializer.authorize(
            &planned.plan,
            snapshot,
            &request.projects,
            request.repositories.as_deref(),
            None,
            root,
        )?;
        let key = InvocationKey::derived(authorized.digest(), root);
        self.materializer.materialize(&authorized, &key, None).await?;
        Ok(planned.closure())
    }

    /// Materialize `selection`'s closure from `snapshot` into `root`;
    /// returns the closure's repository ids, sorted.
    pub(crate) async fn materialize(
        &self,
        selection: &Selection,
        snapshot: &ResolutionSnapshot,
        root: &Path,
    ) -> Result<Vec<String>, PrepareError> {
        let planned = self.plan_selection(selection, snapshot).await?;
        self.materialize_planned(&planned, snapshot, root).await
    }

    /// The selection's artifact, and for a composable backend each member's.
    /// `paths`, when given, is a path subset the layout at `root` holds of
    /// one repository (a sparse working tree): it is passed to the backend
    /// as the configuration key [`PATHS_CONFIGURATION_KEY`], so the
    /// artifact's identity differs from the whole repository's.
    pub(crate) async fn produce(
        &self,
        descriptor: &WorkspaceStartingPointDescriptor,
        described: &BackendDescription,
        root: &Path,
        paths: Option<&ContractPaths>,
    ) -> Result<(Artifact, BTreeMap<String, String>), PrepareError> {
        let members: BTreeMap<String, Member> = descriptor
            .inputs
            .closure
            .iter()
            .map(|id| {
                let entry = descriptor.inputs.commit_map.get(id).ok_or_else(|| {
                    PrepareError::Invalid(format!("closure repository {id} has no commit"))
                })?;
                Ok((
                    id.clone(),
                    Member {
                        revision: entry.commit.clone(),
                        path: entry.path.clone(),
                    },
                ))
            })
            .collect::<Result<_, PrepareError>>()?;
        let mut configuration = configuration_of(descriptor)?;
        if let Some(paths) = paths {
            let value = serde_json::to_value(paths)
                .map_err(|error| PrepareError::Invalid(format!("paths: {error}")))?;
            configuration.insert(PATHS_CONFIGURATION_KEY.to_string(), value);
        }
        let toolchain = toolchain_of(descriptor);
        let workspace_root = root.to_string_lossy().into_owned();
        match described.mode {
            CacheMode::WholeWorkspace => {
                let artifact = self.backend.produce(ProduceParams {
                    tenant: self.tenant.clone(),
                    members,
                    configuration,
                    toolchain,
                    workspace_root,
                })?;
                Ok((artifact, BTreeMap::new()))
            }
            CacheMode::Composable => {
                let mut per_member = BTreeMap::new();
                for (id, member) in &members {
                    let index = member_index_digest(
                        described,
                        &self.tenant,
                        id,
                        member,
                        &configuration,
                        &toolchain,
                    )?;
                    if let Some(identity) = self.reused_member(&index)? {
                        per_member.insert(id.clone(), identity);
                        continue;
                    }
                    let artifact = self.backend.produce(ProduceParams {
                        tenant: self.tenant.clone(),
                        members: BTreeMap::from([(id.clone(), member.clone())]),
                        configuration: configuration.clone(),
                        toolchain: toolchain.clone(),
                        workspace_root: workspace_root.clone(),
                    })?;
                    if artifact.members.keys().ne(std::iter::once(id)) {
                        return Err(PrepareError::Backend(format!(
                            "produce for {id} answered an artifact over {:?}",
                            artifact.members.keys().collect::<Vec<_>>()
                        )));
                    }
                    write_json_atomically(
                        &self.state.member_index_path(&index),
                        &MemberIndexEntry {
                            identity: artifact.identity.clone(),
                        },
                    )?;
                    per_member.insert(id.clone(), artifact.identity.clone());
                }
                let mut identities: Vec<String> = per_member.values().cloned().collect();
                identities.sort();
                identities.dedup();
                let artifact = self.backend.combine(CombineParams {
                    artifacts: identities,
                })?;
                Ok((artifact, per_member))
            }
        }
    }

    /// A composable member's artifact recorded for exactly these inputs,
    /// still held by the backend and recorded, if any.
    fn reused_member(&self, index: &str) -> Result<Option<String>, PrepareError> {
        let path = self.state.member_index_path(index);
        let entry: MemberIndexEntry = match std::fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .map_err(|error| io_error(format!("read {}", path.display()), error))?,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(io_error(format!("read {}", path.display()), error)),
        };
        Ok(self.backend_holds(&entry.identity).then_some(entry.identity))
    }

    /// Check `artifact` against the descriptor: it covers exactly the
    /// closure at the descriptor's revisions and paths.
    pub(crate) fn complete(
        &self,
        artifact: Artifact,
        described: &BackendDescription,
        descriptor: &WorkspaceStartingPointDescriptor,
    ) -> Result<Artifact, PrepareError> {
        let expected: BTreeMap<&String, (&String, &String)> = descriptor
            .inputs
            .commit_map
            .iter()
            .filter(|(id, _)| descriptor.inputs.closure.contains(id))
            .map(|(id, entry)| (id, (&entry.commit, &entry.path)))
            .collect();
        let actual: BTreeMap<&String, (&String, &String)> = artifact
            .members
            .iter()
            .map(|(id, member)| (id, (&member.revision, &member.path)))
            .collect();
        if expected != actual {
            return Err(PrepareError::Backend(format!(
                "{} answered an artifact over {actual:?}, not the selection {expected:?}",
                described.name
            )));
        }
        Ok(artifact)
    }

    /// Register `artifact` and, for a combined one, each of its parts.
    pub(crate) fn register(
        &self,
        starting_point: &str,
        described: &BackendDescription,
        artifact: &Artifact,
    ) -> Result<(), PrepareError> {
        let records = self.state.records()?;
        for part in &artifact.parents {
            records.register(&ArtifactRecord::new(starting_point, described, &leaf(part)))?;
        }
        records.register(&ArtifactRecord::new(starting_point, described, artifact))?;
        Ok(())
    }

    /// Remove `key`'s materialized roots that no baseline record owns: a
    /// crashed attempt's. Only directories this preparer names for the key
    /// (`<key>-…` below `roots/`) are touched, under the key's lock.
    pub(crate) fn discard_unrecorded_roots(&self, key: &UpdaterKey) -> Result<(), PrepareError> {
        let prefix = format!("nsp-{}-", key.digest());
        let dir = self.state.roots_dir();
        let entries = std::fs::read_dir(&dir)
            .map_err(|error| io_error(format!("list {}", dir.display()), error))?;
        for entry in entries {
            let entry =
                entry.map_err(|error| io_error(format!("list {}", dir.display()), error))?;
            let name = entry.file_name().to_string_lossy().into_owned();
            // The materializer stages beside the destination
            // (`.<destination>.staging-…`); a crashed one's staging is ours too.
            let owner = name.trim_start_matches('.');
            if !owner.starts_with(&prefix) {
                continue;
            }
            let baseline = owner.split('.').next().unwrap_or(owner);
            if name.starts_with('.') || !self.views.has_baseline(baseline)? {
                remove_tree(&entry.path())?;
            }
        }
        Ok(())
    }

    /// Release the key's earlier baselines that no session instance uses,
    /// and their roots. One still in use is kept and retried on a later pass.
    pub(crate) fn retire_replaced(
        &self,
        key: &UpdaterKey,
        current: &str,
    ) -> Result<(), PrepareError> {
        let prefix = format!("nsp-{}-", key.digest());
        let retire: Vec<String> = self
            .views
            .baselines()?
            .into_iter()
            .map(|record| record.id)
            .filter(|id| id.starts_with(&prefix) && id != current)
            .collect();
        if retire.is_empty() {
            return Ok(());
        }
        let report = self.views.cleanup(&retire)?;
        for id in report.removed_baselines {
            remove_tree(&self.state.roots_dir().join(id))?;
        }
        Ok(())
    }
}

/// A combined artifact's part as an artifact of its own (a leaf).
pub(crate) fn leaf(part: &ArtifactPart) -> Artifact {
    Artifact {
        identity: part.identity.clone(),
        members: part.members.clone(),
        content_digest: part.content_digest.clone(),
        parents: Vec::new(),
    }
}

#[derive(Serialize, Deserialize)]
struct MemberIndexEntry {
    identity: String,
}

/// The digest under which a composable member's artifact is indexed: every
/// input its identity depends on, by the backend contract's laws.
fn member_index_digest(
    described: &BackendDescription,
    tenant: &str,
    repository: &str,
    member: &Member,
    configuration: &Map<String, Value>,
    toolchain: &BTreeMap<String, String>,
) -> Result<String, PrepareError> {
    canonical_hex(&serde_json::json!({
        "version": 1,
        "backend": { "name": described.name, "version": described.version },
        "tenant": tenant,
        "repository": repository,
        "member": member,
        "configuration": configuration,
        "toolchain": toolchain,
    }))
    .map(|hex| format!("m{hex}"))
    .map_err(|error| PrepareError::Invalid(format!("member inputs: {error}")))
}

/// A backend `produce`'s configuration and toolchain.
pub type ProduceInputs = (Map<String, Value>, BTreeMap<String, String>);

/// The configuration and toolchain the preparer passes to the backend's
/// `produce` for `descriptor` (the recipe's commands and environment; the
/// definition's toolchain plus the host platform), so a caller can produce
/// the same artifact in another backend.
pub fn produce_inputs(
    descriptor: &WorkspaceStartingPointDescriptor,
) -> Result<ProduceInputs, PrepareError> {
    Ok((configuration_of(descriptor)?, toolchain_of(descriptor)))
}

/// The configuration passed to the backend: the recipe's commands and
/// environment, uninterpreted.
fn configuration_of(
    descriptor: &WorkspaceStartingPointDescriptor,
) -> Result<Map<String, Value>, PrepareError> {
    let recipe = &descriptor.inputs.recipe;
    let mut configuration = Map::new();
    configuration.insert(
        "commands".to_string(),
        serde_json::to_value(&recipe.commands)
            .map_err(|error| PrepareError::Invalid(error.to_string()))?,
    );
    configuration.insert(
        "environment".to_string(),
        serde_json::to_value(&recipe.environment)
            .map_err(|error| PrepareError::Invalid(error.to_string()))?,
    );
    Ok(configuration)
}

/// The toolchain passed to the backend: the definition's, plus the host
/// platform.
fn toolchain_of(descriptor: &WorkspaceStartingPointDescriptor) -> BTreeMap<String, String> {
    let platform = &descriptor.inputs.platform;
    let mut toolchain = platform.toolchain.clone();
    toolchain.insert(
        PLATFORM_TOOLCHAIN_KEY.to_string(),
        format!("{}-{}", platform.os, platform.arch),
    );
    toolchain
}

/// The baseline id of `key` for a descriptor and backend: `nsp-<key>-<inputs>`,
/// so a key's baselines are recognizable and an input change is a new one.
pub(crate) fn baseline_id(
    key: &UpdaterKey,
    cache_key: &str,
    backend: &RecordedBackend,
) -> Result<String, PrepareError> {
    let hex = canonical_hex(&serde_json::json!({
        "cache_key": cache_key,
        "backend": backend,
    }))
    .map_err(|error| PrepareError::Invalid(format!("baseline inputs: {error}")))?;
    Ok(format!(
        "nsp-{}-{}",
        key.digest(),
        &hex[..24.min(hex.len())]
    ))
}

/// Remove a directory this preparer created (never following a symbolic
/// link out of it); one already gone is fine.
pub(crate) fn remove_tree(path: &Path) -> Result<(), PrepareError> {
    match std::fs::symlink_metadata(path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(io_error(format!("inspect {}", path.display()), error)),
        Ok(meta) if meta.file_type().is_dir() => std::fs::remove_dir_all(path)
            .map_err(|error| io_error(format!("remove {}", path.display()), error)),
        Ok(_) => std::fs::remove_file(path)
            .map_err(|error| io_error(format!("remove {}", path.display()), error)),
    }
}

#[cfg(test)]
mod subsets_dir_tests {
    use super::PreparationState;

    /// WA3b T1(b): the session-subset state lives in `subsets/`, and a
    /// preparer's state from before the rename moves there once, with its
    /// content, when the state is opened; `views/` is gone afterwards.
    #[test]
    fn a_preparers_views_directory_moves_to_subsets_once() {
        let root = tempfile::tempdir().expect("state root");
        std::fs::create_dir_all(root.path().join("views/instance-a")).unwrap();
        std::fs::write(root.path().join("views/instance-a/record.json"), b"{}").unwrap();

        let state = PreparationState::open(root.path()).expect("open the state");
        assert_eq!(state.subsets_dir(), state.root().join("subsets"));
        assert!(
            state.subsets_dir().join("instance-a/record.json").is_file(),
            "the old state moved"
        );
        assert!(!state.root().join("views").exists(), "views/ is gone");

        // Opening again changes nothing.
        let again = PreparationState::open(root.path()).expect("reopen");
        assert!(again.subsets_dir().join("instance-a/record.json").is_file());
    }
}
