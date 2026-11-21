// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Contracted sessions: a session that starts from a published named
//! starting point and keeps only some of its repositories
//! (`specs/Named-Starting-Points.md` § "A contracted session (NSP4)";
//! campaign milestone NSP4).
//!
//! 1. [`plan_contraction`] computes the **contraction record** from the key's
//!    publication and the remaining selection. The record is sealed into the
//!    session's admitted contract (`ExecutionContract.contraction`, through
//!    `ah_execution_profiles::admission::SealInputs::contraction`), and the
//!    preparation reads it back from there.
//! 2. [`Preparer::start_session`] prepares exactly what the record says,
//!    refusing a record that no longer matches the publication, and a
//!    remaining selection whose dependency closure (planned, before anything
//!    is prepared, from the publication's resolution snapshot) reaches a
//!    removed repository:
//!    - full selection: the publication's baseline and artifact unchanged;
//!    - composable backend: `contract(artifact, removed)` and WA3's
//!      copy-on-write instance of the publication's baseline with the removed
//!      repositories parked (the warm start is kept);
//!    - whole-workspace backend, a composable backend that answers
//!      `rebuild`, or a baseline holding content outside every repository
//!      directory: a **contracted baseline** prepared from the remaining
//!      selection itself (materialized, produced, recorded, built and
//!      captured), reported as the slower path.
//!
//!    The session's cache artifact is exported from the executor's backend
//!    store and imported into a store of its own inside the session root
//!    ([`SESSION_CACHE_DIR`]); nothing else of the backend store is in the
//!    view, and on a hosted executor the preparer's state is hidden
//!    ([`Preparer::new`] registers it with the view store).
//! 3. [`Preparer::contracted_image_layers`] lists the layers of the
//!    contracted starting point's image: one per remaining repository, then
//!    the session cache. The local image adapter builds the image from them,
//!    never by deleting content from a larger image.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use ah_cache_algebra::protocol::{
    Artifact, CacheMode, ContractOutcome, ContractParams, ExportParams, ImportParams,
};
use ah_cache_algebra::records::RecordedBackend;
use ah_domain_types::sandbox::SandboxKind;
use ah_domain_types::workspace_starting_point::WorkspaceStartingPointDescriptor;
use ah_project_materializer::protocol::{Plan, ResolutionSnapshot};
use ah_project_materializer::snapshots::SnapshotStore;
use ah_rest_api_contract::ContractContraction;
use ah_session_view::{ExecutorPlacement, PublishedSessionView, SessionViewRequest};
use serde::{Deserialize, Serialize};

use crate::definition::Selection;
use crate::prepare::{
    PlannedSelection, PrepareError, Preparer, Publication, SessionCacheBackends,
    ShippedSessionBackends, UpdaterKey, baseline_id, io_error,
};

/// The session's own cache store, relative to the session root: a store of
/// the publication's backend holding exactly the session's cache artifact.
pub const SESSION_CACHE_DIR: &str = ".ah-cache";

/// The reference prefix of a contracted baseline's updater key:
/// `contracted-<digest of the remaining selection>`.
pub const CONTRACTED_REFERENCE_PREFIX: &str = "contracted-";

/// How the session got its cache artifact, as it reports it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "cache_path", rename_all = "kebab-case")]
pub enum CachePath {
    /// The full selection: the publication's artifact and baseline.
    Unchanged,
    /// A composable backend's `contract` of the publication's artifact, on
    /// WA3's copy-on-write instance of the publication's baseline.
    Contracted,
    /// The slower path: an artifact and baseline prepared over the remaining
    /// selection.
    Rebuilt {
        /// Why the artifact could not be contracted.
        reason: String,
    },
}

/// What a session starts from: whose publication, under which contraction
/// record, where it runs.
pub struct SessionStart<'a> {
    /// The key whose current publication the session starts from.
    pub key: &'a UpdaterKey,
    /// The contraction record from the session's admitted contract.
    pub contraction: &'a ContractContraction,
    /// The session.
    pub session_id: String,
    /// Where the session runs (`enforced` on a hosted executor).
    pub placement: ExecutorPlacement,
    /// The session's sandbox backend.
    pub backend: SandboxKind,
    /// The OS of the host the sandbox runs on.
    pub host_os: String,
}

/// A prepared session: its published view, with its cache artifact imported.
#[derive(Debug)]
pub struct PreparedSession {
    /// The published view (WA3); its first sandboxed command is started
    /// through it.
    pub view: PublishedSessionView,
    /// The baseline the view is an instance of.
    pub baseline_id: String,
    /// The session's cache artifact.
    pub artifact: Artifact,
    /// How it was obtained.
    pub cache_path: CachePath,
    /// The session's cache store (`<session-root>/.ah-cache`).
    pub cache_dir: PathBuf,
    /// The contraction record it was prepared under.
    pub contraction: ContractContraction,
}

/// One layer of a contracted starting point's image: the host directory
/// `source`, placed at `target` (relative) in the image.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImageLayerSource {
    /// The directory on the host.
    pub source: PathBuf,
    /// Its path in the image, relative to the image's workspace root.
    pub target: String,
}

/// The contraction record of a session that keeps `remaining` of
/// `publication`'s closure (`specs/Named-Starting-Points.md` § "A contracted
/// session"). `reason` is required exactly when something is removed.
pub fn plan_contraction(
    publication: &Publication,
    remaining: &[String],
    reason: Option<&str>,
) -> Result<ContractContraction, PrepareError> {
    let closure: BTreeSet<&String> = publication.closure.iter().collect();
    let kept: BTreeSet<&String> = remaining.iter().collect();
    let unknown: Vec<&&String> = kept.iter().filter(|id| !closure.contains(**id)).collect();
    if !unknown.is_empty() {
        return Err(PrepareError::Contraction(format!(
            "starting point {} does not hold {unknown:?}; its closure is {:?}",
            publication.key.starting_point, publication.closure
        )));
    }
    if kept.is_empty() {
        return Err(PrepareError::Contraction(format!(
            "a contraction of starting point {} must keep a repository",
            publication.key.starting_point
        )));
    }
    let removed: Vec<String> = closure
        .iter()
        .filter(|id| !kept.contains(**id))
        .map(|id| (*id).clone())
        .collect();
    let reason = match (removed.is_empty(), reason.map(str::trim)) {
        (true, _) => None,
        (false, Some(reason)) if !reason.is_empty() => Some(reason.to_string()),
        (false, _) => {
            return Err(PrepareError::Contraction(format!(
                "removing {removed:?} from starting point {} needs a reason",
                publication.key.starting_point
            )));
        }
    };
    let composable = publication.backend.mode == CacheMode::Composable;
    let mut removed_artifacts: Vec<String> = Vec::new();
    let mut rebuilt_artifacts = Vec::new();
    if !removed.is_empty() {
        if composable {
            removed_artifacts = removed
                .iter()
                .filter_map(|id| publication.member_artifacts.get(id).cloned())
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect();
        } else {
            rebuilt_artifacts.push(publication.artifact.clone());
        }
    }
    Ok(ContractContraction {
        starting_point: publication.key.starting_point.clone(),
        artifact: publication.artifact.clone(),
        cache_mode: publication.backend.mode.as_str().to_string(),
        remaining_repositories: kept.into_iter().cloned().collect(),
        removed_repositories: removed,
        removed_artifacts,
        rebuilt_artifacts,
        reason,
        removal_reasons: BTreeMap::new(),
    })
}

/// The paths below `root` that lie outside every repository directory in
/// `repository_paths` (relative paths) and outside the directories leading
/// to them: content a recipe wrote at the workspace level, which a composable
/// backend's per-repository artifacts do not account for. `.ah-parked` (WA3's
/// parking directory) is not content.
pub fn content_outside_repositories(
    root: &Path,
    repository_paths: &[String],
) -> Result<Vec<String>, PrepareError> {
    let repositories: BTreeSet<PathBuf> = repository_paths.iter().map(PathBuf::from).collect();
    // Every proper ancestor of a repository path is a directory that only
    // leads to repositories.
    let mut leading: BTreeSet<PathBuf> = BTreeSet::from([PathBuf::new()]);
    for path in &repositories {
        let mut ancestor = path.clone();
        while ancestor.pop() {
            leading.insert(ancestor.clone());
        }
    }
    let mut outside = Vec::new();
    for dir in &leading {
        let entries = std::fs::read_dir(root.join(dir))
            .map_err(|error| io_error(format!("list {}", root.join(dir).display()), error))?;
        for entry in entries {
            let entry = entry
                .map_err(|error| io_error(format!("list {}", root.join(dir).display()), error))?;
            let relative = dir.join(entry.file_name());
            if dir.as_os_str().is_empty() && entry.file_name() == ".ah-parked" {
                continue;
            }
            let is_dir = entry.file_type().is_ok_and(|kind| kind.is_dir());
            if repositories.contains(&relative) || (is_dir && leading.contains(&relative)) {
                continue;
            }
            outside.push(relative.to_string_lossy().into_owned());
        }
    }
    outside.sort();
    Ok(outside)
}

/// The digest naming a remaining selection's contracted key.
fn selection_digest(remaining: &[String]) -> Result<String, PrepareError> {
    ah_cache_algebra::digest::canonical_hex(&remaining)
        .map(|hex| hex[..16.min(hex.len())].to_string())
        .map_err(|error| PrepareError::Invalid(format!("remaining selection: {error}")))
}

/// `descriptor` restricted to `remaining`: the closure and commit map of the
/// remaining repositories, everything else unchanged.
fn restricted(
    descriptor: &WorkspaceStartingPointDescriptor,
    remaining: &[String],
) -> WorkspaceStartingPointDescriptor {
    let mut restricted = descriptor.clone();
    restricted.inputs.closure.retain(|id| remaining.contains(id));
    restricted.inputs.commit_map.retain(|id, _| remaining.contains(id));
    restricted
}

/// A publication's closure as its materializer plans it
/// ([`Preparer::closure_dependencies`]).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ClosurePlan {
    /// Each closure repository and the closure repositories it depends on
    /// (sorted).
    pub dependencies: BTreeMap<String, Vec<String>>,
    /// The workspace source and every closure repository's remote, as the
    /// snapshot records them (a single-tenant executor lets the confined
    /// fetches read the local ones).
    pub remotes: Vec<String>,
}

/// The remaining selection's checked plan and the snapshot it was planned
/// from ([`Preparer::plan_remaining`]).
struct RemainingPlan {
    snapshot: ResolutionSnapshot,
    planned: PlannedSelection,
}

/// The dependency edges of `plan` from a repository of `remaining` to one
/// outside it, as `repository → dependency`, sorted.
fn cut_edges(plan: &Plan, remaining: &[String]) -> Vec<String> {
    let kept: BTreeSet<&String> = remaining.iter().collect();
    let mut edges: Vec<String> = plan
        .repositories
        .iter()
        .filter(|repo| kept.contains(&repo.id))
        .flat_map(|repo| {
            repo.depends_on
                .iter()
                .filter(|dependency| !kept.contains(dependency))
                .map(move |dependency| format!("{} → {dependency}", repo.id))
        })
        .collect();
    edges.sort();
    edges
}

impl Preparer {
    /// Prepare the session `start` describes, from its key's current
    /// publication and exactly as its contraction record says
    /// (`specs/Named-Starting-Points.md` § "A contracted session").
    ///
    /// Refused before anything is prepared when the record does not match
    /// the publication (another artifact, closure or backend mode: the
    /// starting point moved since admission), the preparer's backend is not
    /// the publication's, or, when something is removed, the remaining
    /// selection's dependency closure (planned from the publication's
    /// resolution snapshot; a publication without one is refused) is wider
    /// than the remaining selection, which names each cut
    /// `repository → dependency` edge. The last holds on the composable and
    /// the rebuild path alike. A failure after the view is published ends the
    /// instance, so cleanup removes it.
    pub async fn start_session(
        &self,
        start: &SessionStart<'_>,
    ) -> Result<PreparedSession, PrepareError> {
        let publication = self.state.publication(start.key)?.ok_or_else(|| {
            PrepareError::Contraction(format!(
                "starting point {} has no publication for {} / {}",
                start.key.starting_point, start.key.environment, start.key.reference
            ))
        })?;
        let record = start.contraction;
        let mut expected = plan_contraction(
            &publication,
            &record.remaining_repositories,
            record.reason.as_deref(),
        )?;
        // Admission's per-repository explanation (NSP5) is not derived from
        // the publication; sealing checked that it names exactly the removed
        // repositories.
        expected.removal_reasons = record.removal_reasons.clone();
        if &expected != record {
            return Err(PrepareError::Contraction(format!(
                "the contraction record of the admitted contract does not match starting point \
                 {}'s current publication (it moved since admission; admit the session again): \
                 recorded {record:?}, now {expected:?}",
                publication.key.starting_point
            )));
        }
        let described = self.backend.describe()?;
        let backend = RecordedBackend {
            name: described.name.clone(),
            version: described.version.clone(),
            mode: described.mode,
        };
        if backend != publication.backend {
            return Err(PrepareError::Contraction(format!(
                "the publication was produced by {:?}, but the preparer runs {backend:?}",
                publication.backend
            )));
        }
        let remaining = record.remaining_repositories.clone();

        // A removed repository a remaining one depends on cannot be
        // contracted away, on either path: the remaining selection's closure
        // is planned (nothing is materialized) and a wider closure is refused
        // before anything is prepared. The full selection's closure is the
        // publication's own, so there is nothing to cut.
        let planned = if record.removed_repositories.is_empty() {
            None
        } else {
            Some(self.plan_remaining(&publication, &remaining).await?)
        };

        // Decide the artifact and the baseline the view is an instance of.
        let (baseline, artifact, cache_path) = if record.removed_repositories.is_empty() {
            let artifact = self.recorded_artifact(&publication.artifact)?;
            (
                publication.baseline_id.clone(),
                artifact,
                CachePath::Unchanged,
            )
        } else {
            match self.contract_in_place(&publication, record)? {
                Ok(artifact) => (
                    publication.baseline_id.clone(),
                    artifact,
                    CachePath::Contracted,
                ),
                Err(reason) => {
                    let planned = planned.as_ref().ok_or_else(|| {
                        PrepareError::Contraction(
                            "the remaining selection was not planned".to_string(),
                        )
                    })?;
                    let (baseline, artifact) =
                        self.contracted_baseline(&publication, &remaining, planned).await?;
                    (baseline, artifact, CachePath::Rebuilt { reason })
                }
            }
        };

        let view = self.views.prepare(&SessionViewRequest {
            session_id: start.session_id.clone(),
            baseline_id: baseline.clone(),
            selection: remaining,
            placement: start.placement,
            backend: start.backend,
            host_os: start.host_os.clone(),
            fallback: None,
        })?;
        let cache_dir = view.session_root().join(SESSION_CACHE_DIR);
        if let Err(error) = self.deliver(&artifact, &cache_dir) {
            // The instance never reaches a session: end it so cleanup
            // removes it with whatever was imported.
            let _ = self.views.end_session(&view.record().id);
            return Err(error);
        }
        Ok(PreparedSession {
            view,
            baseline_id: baseline,
            artifact,
            cache_path,
            cache_dir,
            contraction: record.clone(),
        })
    }

    /// End a prepared session: its instance is marked ended, then removed
    /// with every contracted baseline of its key no other session uses.
    pub fn end_session(
        &self,
        key: &UpdaterKey,
        session: &PreparedSession,
    ) -> Result<(), PrepareError> {
        self.views.end_session(&session.view.record().id)?;
        if let CachePath::Rebuilt { .. } = session.cache_path {
            let contracted =
                self.contracted_key(key, &session.contraction.remaining_repositories)?;
            self.retire_replaced(&contracted, "")?;
        } else {
            self.views.cleanup(&[])?;
        }
        Ok(())
    }

    /// The layers of the contracted starting point's image for `session`:
    /// one per remaining repository (its directory in the baseline the
    /// session's view is an instance of, which holds only its own content on
    /// the composable path and only the remaining selection on the rebuild
    /// path), then the session's cache store. Nothing is taken from a
    /// removed repository, so no layer can hold its bytes.
    pub fn contracted_image_layers(
        &self,
        session: &PreparedSession,
    ) -> Result<Vec<ImageLayerSource>, PrepareError> {
        let baseline = self.views.baseline(&session.baseline_id)?;
        let remaining: BTreeSet<&String> =
            session.contraction.remaining_repositories.iter().collect();
        let mut layers = Vec::new();
        for repository in &baseline.repositories {
            if remaining.contains(&repository.id) {
                layers.push(ImageLayerSource {
                    source: baseline.root.join(&repository.path),
                    target: repository.path.clone(),
                });
            }
        }
        if layers.len() != remaining.len() {
            return Err(PrepareError::Contraction(format!(
                "baseline {} does not hold every remaining repository {remaining:?}",
                baseline.id
            )));
        }
        layers.push(ImageLayerSource {
            source: session.cache_dir.clone(),
            target: SESSION_CACHE_DIR.to_string(),
        });
        Ok(layers)
    }

    /// The artifact record of `identity` as a wire artifact (members and
    /// content digest; a combined artifact's parents are its recorded
    /// leaves).
    fn recorded_artifact(&self, identity: &str) -> Result<Artifact, PrepareError> {
        let records = self.state.records()?;
        let record = records.get(identity)?.ok_or_else(|| {
            PrepareError::Contraction(format!("artifact {identity} has no record"))
        })?;
        let mut parents = Vec::new();
        for parent in &record.parents {
            let leaf = records.get(parent)?.ok_or_else(|| {
                PrepareError::Contraction(format!("artifact {parent} has no record"))
            })?;
            parents.push(ah_cache_algebra::protocol::ArtifactPart {
                identity: leaf.identity,
                members: leaf.members,
                content_digest: leaf.content_digest,
            });
        }
        Ok(Artifact {
            identity: record.identity,
            members: record.members,
            content_digest: record.content_digest,
            parents,
        })
    }

    /// The composable path: `Ok(Ok(artifact))` with the contracted artifact,
    /// recorded; `Ok(Err(reason))` when the session must take the rebuild
    /// path instead (a whole-workspace backend, a backend answering
    /// `rebuild`, content outside the repositories in the baseline).
    fn contract_in_place(
        &self,
        publication: &Publication,
        record: &ContractContraction,
    ) -> Result<Result<Artifact, String>, PrepareError> {
        if publication.backend.mode == CacheMode::WholeWorkspace {
            return Ok(Err(
                "a whole-workspace cache cannot be contracted; it is produced over the \
                 remaining selection"
                    .to_string(),
            ));
        }
        let baseline = self.views.baseline(&publication.baseline_id)?;
        let paths: Vec<String> = baseline.repositories.iter().map(|r| r.path.clone()).collect();
        let outside = content_outside_repositories(&baseline.root, &paths)?;
        if !outside.is_empty() {
            return Ok(Err(format!(
                "the baseline holds {outside:?} outside every repository directory, which may \
                 derive from a removed repository; the remaining selection is prepared on its own"
            )));
        }
        let artifact = match self.backend.contract(ContractParams {
            artifact: publication.artifact.clone(),
            excluded: record.removed_repositories.clone(),
        })? {
            ContractOutcome::Contracted { artifact } => artifact,
            ContractOutcome::Rebuild { reason } => {
                return Ok(Err(format!("the backend answered rebuild: {reason}")));
            }
        };
        // The backend's answer is checked, not trusted: exactly the
        // remaining selection, and no part covering a removed repository.
        let remaining: BTreeSet<&String> = record.remaining_repositories.iter().collect();
        let members: BTreeSet<&String> = artifact.members.keys().collect();
        let foreign: Vec<&ah_cache_algebra::protocol::ArtifactPart> = artifact
            .parents
            .iter()
            .filter(|part| part.members.keys().any(|id| !remaining.contains(id)))
            .collect();
        if members != remaining || !foreign.is_empty() {
            return Err(PrepareError::Backend(format!(
                "contract of {} without {:?} answered an artifact over {members:?} (parts \
                 outside the remaining selection: {foreign:?}), not the remaining selection \
                 {remaining:?}",
                publication.artifact, record.removed_repositories
            )));
        }
        let described = self.backend.describe()?;
        self.register(&publication.key.starting_point, &described, &artifact)?;
        Ok(Ok(artifact))
    }

    /// The resolution snapshot `publication` was prepared from. Refused
    /// (fail closed) when the publication records none or the snapshot is
    /// no longer recorded: the remaining selection's closure cannot be
    /// checked without it.
    fn publication_snapshot(
        &self,
        publication: &Publication,
    ) -> Result<ResolutionSnapshot, PrepareError> {
        let Some(snapshot_id) = publication.snapshot_id.as_deref() else {
            return Err(PrepareError::Contraction(format!(
                "starting point {}'s publication records no resolution snapshot, so the \
                 remaining selection's dependency closure cannot be checked; prepare it again",
                publication.key.starting_point
            )));
        };
        SnapshotStore::new(&self.materializer.dirs().state_dir)
            .get(snapshot_id)
            .map_err(|error| PrepareError::Contraction(format!("snapshot {snapshot_id}: {error}")))?
            .ok_or_else(|| {
                PrepareError::Contraction(format!(
                    "the resolution snapshot {snapshot_id} the starting point was prepared from \
                     is not recorded; prepare it again"
                ))
            })
    }

    /// Plan the remaining selection's dependency closure from the
    /// publication's snapshot, refusing a closure wider than the remaining
    /// selection and naming each cut dependency edge
    /// (`repository → dependency`). Nothing is materialized.
    async fn plan_remaining(
        &self,
        publication: &Publication,
        remaining: &[String],
    ) -> Result<RemainingPlan, PrepareError> {
        let snapshot = self.publication_snapshot(publication)?;
        let selection = Selection::Repositories {
            repositories: remaining.to_vec(),
        };
        let planned = self.plan_selection(&selection, &snapshot).await?;
        let edges = cut_edges(&planned.plan, remaining);
        let closure = planned.closure();
        if !edges.is_empty() || closure != remaining {
            return Err(PrepareError::Contraction(format!(
                "the remaining selection {remaining:?} of starting point {} depends on removed \
                 repositories ({}); its dependency closure is {closure:?}, and a removed \
                 repository a remaining one depends on cannot be contracted away",
                publication.key.starting_point,
                if edges.is_empty() {
                    "the materializer widened the closure".to_string()
                } else {
                    edges.join(", ")
                }
            )));
        }
        Ok(RemainingPlan { snapshot, planned })
    }

    /// The dependency edges of `publication`'s closure: each closure
    /// repository and the closure repositories it depends on, planned (not
    /// materialized) from the publication's recorded resolution snapshot.
    /// Admission reads them to offer a contraction that keeps the closure
    /// closed (`specs/Named-Starting-Points.md` § "Eligibility at admission
    /// (NSP5)"). A publication without a recorded snapshot is refused, as
    /// [`Self::start_session`] refuses it.
    pub async fn closure_dependencies(
        &self,
        publication: &Publication,
    ) -> Result<ClosurePlan, PrepareError> {
        let snapshot = self.publication_snapshot(publication)?;
        let selection = Selection::Repositories {
            repositories: publication.closure.clone(),
        };
        let planned = self.plan_selection(&selection, &snapshot).await?;
        let closure: BTreeSet<&String> = publication.closure.iter().collect();
        let mut dependencies = BTreeMap::new();
        let mut remotes = vec![snapshot.source.repository.clone()];
        for repository in &planned.plan.repositories {
            remotes.push(repository.url.clone());
            if !closure.contains(&repository.id) {
                return Err(PrepareError::Contraction(format!(
                    "the plan of starting point {}'s closure holds {}, which its publication \
                     does not; prepare it again",
                    publication.key.starting_point, repository.id
                )));
            }
            let mut depends_on: Vec<String> = repository
                .depends_on
                .iter()
                .filter(|dependency| closure.contains(dependency))
                .cloned()
                .collect();
            depends_on.sort();
            depends_on.dedup();
            dependencies.insert(repository.id.clone(), depends_on);
        }
        for id in &publication.closure {
            dependencies.entry(id.clone()).or_default();
        }
        Ok(ClosurePlan {
            dependencies,
            remotes,
        })
    }

    /// End the prepared session of `session_id` that started from `key`
    /// under `contraction`, when its preparation outlived the
    /// [`PreparedSession`] handle (an executor that releases the session
    /// later, by id): its instances are marked ended, then removed with every
    /// contracted baseline of its remaining selection no other session uses.
    /// `Ok(false)` when no instance of the session exists.
    pub fn end_session_of(
        &self,
        key: &UpdaterKey,
        session_id: &str,
        contraction: &ContractContraction,
    ) -> Result<bool, PrepareError> {
        let mut ended = false;
        for instance in self.views.instances()? {
            if instance.session_id == session_id {
                self.views.end_session(&instance.id)?;
                ended = true;
            }
        }
        if !ended {
            return Ok(false);
        }
        if !contraction.removed_repositories.is_empty() {
            let contracted = self.contracted_key(key, &contraction.remaining_repositories)?;
            self.retire_replaced(&contracted, "")?;
        }
        self.views.cleanup(&[])?;
        Ok(true)
    }

    /// The updater key of `key`'s contracted baselines for `remaining`.
    fn contracted_key(
        &self,
        key: &UpdaterKey,
        remaining: &[String],
    ) -> Result<UpdaterKey, PrepareError> {
        UpdaterKey::new(
            &key.workspace,
            &key.starting_point,
            &key.environment,
            &format!(
                "{CONTRACTED_REFERENCE_PREFIX}{}",
                selection_digest(remaining)?
            ),
        )
    }

    /// The rebuild path: a baseline and artifact prepared from the remaining
    /// selection itself, under the contracted key's own updater lock, reused
    /// while it exists. Returns the baseline id and the artifact.
    async fn contracted_baseline(
        &self,
        publication: &Publication,
        remaining: &[String],
        planned: &RemainingPlan,
    ) -> Result<(String, Artifact), PrepareError> {
        let Some(descriptor) = publication.descriptor.as_deref() else {
            return Err(PrepareError::Contraction(format!(
                "starting point {}'s publication predates contraction (it records no \
                 descriptor); prepare it again",
                publication.key.starting_point
            )));
        };
        let key = self.contracted_key(&publication.key, remaining)?;
        let _lock = self.state.lock(&key, true)?;
        let described = self.backend.describe()?;
        let backend = RecordedBackend {
            name: described.name.clone(),
            version: described.version.clone(),
            mode: described.mode,
        };
        let descriptor = restricted(descriptor, remaining);
        let baseline = baseline_id(&key, &descriptor.cache_key(), &backend)?;
        let root = self.state.roots_dir().join(&baseline);
        let built_before = self.views.has_baseline(&baseline)?;
        if !built_before {
            self.discard_unrecorded_roots(&key)?;
            // The plan was checked by `plan_remaining` (its closure is
            // exactly the remaining selection) before anything was prepared;
            // exactly that plan is materialized.
            self.materialize_planned(&planned.planned, &planned.snapshot, &root).await?;
        }
        let (artifact, _) = self.produce(&descriptor, &described, &root).await?;
        let artifact = self.complete(artifact, &described, &descriptor)?;
        self.register(&publication.key.starting_point, &described, &artifact)?;
        if !built_before {
            let built = self.views.build_baseline(&baseline, &descriptor, &root)?;
            self.views.publish_built_baseline(built)?;
        }
        Ok((baseline, artifact))
    }

    /// Import `artifact` into the session's own cache store `cache_dir`
    /// through a bundle the executor's backend exports: the store then holds
    /// exactly that artifact.
    fn deliver(&self, artifact: &Artifact, cache_dir: &Path) -> Result<(), PrepareError> {
        let staging = tempfile::TempDir::new_in(self.state.root())
            .map_err(|error| io_error("stage the session's cache bundle", error))?;
        let bundle = staging.path().join("artifact.bundle");
        let exported = self.backend.export(ExportParams {
            artifacts: vec![artifact.identity.clone()],
            destination: bundle.to_string_lossy().into_owned(),
        })?;
        if exported.artifacts != [artifact.identity.clone()] {
            return Err(PrepareError::Backend(format!(
                "export of {} answered {:?}",
                artifact.identity, exported.artifacts
            )));
        }
        std::fs::create_dir_all(cache_dir)
            .map_err(|error| io_error(format!("create {}", cache_dir.display()), error))?;
        let session_backend = match &self.session_backends {
            Some(backends) => backends.open(cache_dir)?,
            None => ShippedSessionBackends(self.backend.describe()?.mode).open(cache_dir)?,
        };
        let imported = session_backend.import(ImportParams {
            bundle: exported.bundle,
            digest: exported.digest,
        })?;
        let identities: BTreeMap<&String, &Artifact> =
            imported.artifacts.iter().map(|a| (&a.identity, a)).collect();
        if identities.len() != 1 || !identities.contains_key(&artifact.identity) {
            return Err(PrepareError::Backend(format!(
                "the session's cache store imported {:?}, not exactly {}",
                identities.keys().collect::<Vec<_>>(),
                artifact.identity
            )));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    //! # Mocks
    //!
    //! None. The missing-snapshot refusal test uses the real preparation
    //! state, the shipped composable backend and a session-view store on a
    //! temporary directory; its materializer client names the test binary
    //! itself as its program, which is never run: the refusal comes before
    //! anything is planned or materialized, and that is what the test shows.

    use super::*;
    use crate::prepare::{PreparationState, shipped_backend};
    use crate::stale::PreparationStamp;
    use ah_project_materializer::protocol::PROTOCOL_VERSION;
    use ah_project_materializer::registry::{DescriptorOrigin, ProjectMaterializerDescriptor};
    use ah_project_materializer::{
        PreparerDirs, PreparerOptions, ProjectMaterializerClient, ProjectMaterializerPreparer,
    };
    use ah_session_view::SessionViewStore;

    /// Poll `future` once: it must be ready (the refusal it is expected to
    /// return comes before its first await point that could suspend).
    fn ready<F: std::future::Future>(future: F) -> F::Output {
        let mut future = std::pin::pin!(future);
        let mut context = std::task::Context::from_waker(std::task::Waker::noop());
        match future.as_mut().poll(&mut context) {
            std::task::Poll::Ready(output) => output,
            std::task::Poll::Pending => panic!("the refusal suspended instead of returning"),
        }
    }

    /// A contracted session of a publication that records no resolution
    /// snapshot is refused (fail closed: the remaining selection's closure
    /// cannot be planned), and nothing is prepared.
    #[test]
    fn contraction_of_a_publication_without_a_snapshot_is_refused() {
        let dir = tempfile::TempDir::new().expect("tempdir");
        let state = PreparationState::open(dir.path().join("state")).expect("state");
        let backend = shipped_backend(&state, CacheMode::Composable).expect("backend");
        let described = ah_cache_algebra::CacheBackend::describe(&backend).expect("describe");
        let views = SessionViewStore::new(state.views_dir(), None).expect("views");
        let program = std::env::current_exe().expect("test binary");
        let client = ProjectMaterializerClient::new(ProjectMaterializerDescriptor {
            id: "unused".to_string(),
            argv: vec![program.display().to_string()],
            protocol_version: PROTOCOL_VERSION,
            config: None,
            required_capabilities: Vec::new(),
            origin: DescriptorOrigin::Builtin,
        })
        .expect("client");
        let materializer = ProjectMaterializerPreparer::new(
            client,
            PreparerDirs {
                cache_dir: dir.path().join("cache"),
                state_dir: dir.path().join("materializer-state"),
            },
            PreparerOptions::default(),
        );
        let key = UpdaterKey::new("ws_01JC0000000000000000000000", "duo", "linux", "tracked")
            .expect("key");
        let publication = Publication {
            key: key.clone(),
            tenant: "org".to_string(),
            baseline_id: "baseline".to_string(),
            cache_key: "cache-key".to_string(),
            closure: vec!["alpha".to_string(), "gamma".to_string()],
            artifact: "artifact".to_string(),
            member_artifacts: BTreeMap::from([
                ("alpha".to_string(), "artifact-alpha".to_string()),
                ("gamma".to_string(), "artifact-gamma".to_string()),
            ]),
            backend: RecordedBackend {
                name: described.name,
                version: described.version,
                mode: described.mode,
            },
            stamp: PreparationStamp {
                definition_digest: "definition".to_string(),
                materializer: "unused@0".to_string(),
                commit_map: BTreeMap::new(),
                tracked_heads: BTreeMap::new(),
            },
            snapshot_id: None,
            descriptor: None,
        };
        state.publish(&publication).expect("publish");
        let preparer = Preparer::new(state, materializer, Box::new(backend), views, "org");
        let record = plan_contraction(&publication, &["alpha".to_string()], Some("not admissible"))
            .expect("record");
        let refused = ready(preparer.start_session(&SessionStart {
            key: &key,
            contraction: &record,
            session_id: "s1".to_string(),
            placement: ExecutorPlacement::Hosted,
            backend: SandboxKind::Local,
            host_os: "linux".to_string(),
        }))
        .expect_err("refused");
        let message = refused.to_string();
        assert!(
            message.contains("records no resolution snapshot"),
            "{message}"
        );
        assert!(preparer.views().instances().expect("instances").is_empty());
        assert!(preparer.views().baselines().expect("baselines").is_empty());
    }

    fn tree(entries: &[&str]) -> tempfile::TempDir {
        let dir = tempfile::TempDir::new().expect("tempdir");
        for entry in entries {
            let path = dir.path().join(entry);
            if let Some(stripped) = entry.strip_suffix('/') {
                std::fs::create_dir_all(dir.path().join(stripped)).unwrap();
            } else {
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::write(&path, b"x").unwrap();
            }
        }
        dir
    }

    /// Content inside repository directories and the parking directory is
    /// not reported; a workspace-level file, a stray directory and a file
    /// beside a nested repository are.
    #[test]
    fn content_outside_repositories_is_found() {
        let clean = tree(&[
            "app/src.txt",
            "app/target/out.txt",
            "libs/core/a",
            ".ah-parked/x/y",
        ]);
        let paths = vec!["app".to_string(), "libs/core".to_string()];
        assert!(content_outside_repositories(clean.path(), &paths).unwrap().is_empty());
        let dirty = tree(&[
            "app/src.txt",
            "libs/core/a",
            "combined.txt",
            "stray/",
            "libs/notes.md",
        ]);
        assert_eq!(
            content_outside_repositories(dirty.path(), &paths).unwrap(),
            vec![
                "combined.txt".to_string(),
                "libs/notes.md".to_string(),
                "stray".to_string()
            ]
        );
    }
}
