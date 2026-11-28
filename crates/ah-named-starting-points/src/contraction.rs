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
    Artifact, CONTRACT_PATHS_SCHEMA_VERSION, CacheMode, ContractOutcome, ContractParams,
    ContractPaths, ExportParams, ImportParams,
};
use ah_cache_algebra::records::RecordedBackend;
use ah_domain_types::sandbox::SandboxKind;
use ah_domain_types::workspace_starting_point::WorkspaceStartingPointDescriptor;
use ah_process_output::ReliableOutput as _;
use ah_project_materializer::protocol::{PathSelection, Plan, ResolutionSnapshot};
use ah_project_materializer::snapshots::SnapshotStore;
use ah_rest_api_contract::{ContractContraction, ContractPathFocus};
use ah_session_subset::focus::{apply_focus, verify_focus};
use ah_session_subset::{
    CacheDelivery, ExecutorPlacement, PublishedSessionSubset, SessionSubsetError,
    SessionSubsetRequest, ViewPathFocus,
};
use serde::{Deserialize, Serialize};

use crate::definition::{FOCUS_ONLY, Selection};
use crate::prepare::{
    PlannedSelection, PrepareError, Preparer, Publication, SessionCacheBackends as _,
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
    pub view: PublishedSessionSubset,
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
/// session"). `reason` is required exactly when something is removed. A
/// publication of a definition that selects path prefixes focuses the
/// session on them ([`plan_path_contraction`] with no focus of its own).
pub fn plan_contraction(
    publication: &Publication,
    remaining: &[String],
    reason: Option<&str>,
) -> Result<ContractContraction, PrepareError> {
    plan_path_contraction(publication, remaining, None, reason)
}

/// [`plan_contraction`], focused on the path prefixes `focus` of one
/// remaining repository (`specs/Named-Starting-Points.md` § "Monorepo path
/// subsets (NSP6)"): the record's `focus`, always `focus-only`
/// (NSP-AREQ11). Without `focus`, the publication's own focus (a definition
/// that selects paths) applies while its repository remains. A focus on a
/// starting point that has one must narrow it: the same repository, each
/// prefix within one of the publication's. With a whole-workspace backend a
/// focused session rebuilds the publication's artifact over the prefixes.
pub fn plan_path_contraction(
    publication: &Publication,
    remaining: &[String],
    focus: Option<&PathSelection>,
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
        (true, Some(reason)) if focus.is_some() && !reason.is_empty() => Some(reason.to_string()),
        (true, _) => None,
        (false, Some(reason)) if !reason.is_empty() => Some(reason.to_string()),
        (false, _) => {
            return Err(PrepareError::Contraction(format!(
                "removing {removed:?} from starting point {} needs a reason",
                publication.key.starting_point
            )));
        }
    };
    let focus = record_focus(publication, &kept, focus)?;
    let composable = publication.backend.mode == CacheMode::Composable;
    let mut removed_artifacts: Vec<String> = Vec::new();
    let mut rebuilt_artifacts = Vec::new();
    if !removed.is_empty() && composable {
        removed_artifacts = removed
            .iter()
            .filter_map(|id| publication.member_artifacts.get(id).cloned())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
    }
    if (!removed.is_empty() || focus.is_some()) && !composable {
        rebuilt_artifacts.push(publication.artifact.clone());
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
        focus,
    })
}

/// The record's path focus: `focus` (checked against the publication's
/// own), else the publication's while its repository remains.
fn record_focus(
    publication: &Publication,
    kept: &BTreeSet<&String>,
    focus: Option<&PathSelection>,
) -> Result<Option<ContractPathFocus>, PrepareError> {
    let trim = |prefix: &String| prefix.strip_suffix('/').unwrap_or(prefix).to_string();
    let within = |path: &str, directory: &str| {
        path == directory || path.strip_prefix(directory).is_some_and(|r| r.starts_with('/'))
    };
    let own = publication.focus.as_ref();
    let (repository, prefixes) = match (focus, own) {
        (None, None) => return Ok(None),
        (None, Some(own)) if !kept.contains(&own.repository) => return Ok(None),
        (None, Some(own)) => (own.repository.clone(), own.prefixes.clone()),
        (Some(focus), own) => {
            if !kept.contains(&focus.repository) {
                return Err(PrepareError::Contraction(format!(
                    "the path focus is on {}, which the session does not keep",
                    focus.repository
                )));
            }
            if let Some(own) = own {
                let narrows = focus.repository == own.repository
                    && focus.prefixes.iter().all(|prefix| {
                        own.prefixes.iter().any(|outer| within(&trim(prefix), &trim(outer)))
                    });
                if !narrows {
                    return Err(PrepareError::Contraction(format!(
                        "starting point {} is focused on {:?} of {}; a session's focus {:?} of \
                         {} must lie within it",
                        publication.key.starting_point,
                        own.prefixes,
                        own.repository,
                        focus.prefixes,
                        focus.repository
                    )));
                }
            }
            (focus.repository.clone(), focus.prefixes.clone())
        }
    };
    let mut prefixes: Vec<String> = prefixes.iter().map(trim).collect();
    prefixes.sort();
    prefixes.dedup();
    if prefixes.is_empty() {
        return Err(PrepareError::Contraction(format!(
            "the path focus on {repository} names no prefix"
        )));
    }
    Ok(Some(ContractPathFocus {
        repository,
        prefixes,
        isolation: FOCUS_ONLY.to_string(),
    }))
}

/// Refuse a session that needs `enforced` isolation over part of a
/// repository, before anything is prepared: a monorepo path subset is
/// focus-only in version 1 (NSP-AREQ11).
fn refuse_enforced_path_focus(
    record: &ContractContraction,
    placement: ExecutorPlacement,
) -> Result<(), PrepareError> {
    match &record.focus {
        Some(focus) if placement == ExecutorPlacement::Hosted => Err(PrepareError::Baseline(
            SessionSubsetError::EnforcedPathIsolation {
                repository: focus.repository.clone(),
            },
        )),
        Some(focus) if focus.isolation != FOCUS_ONLY => Err(PrepareError::Baseline(
            SessionSubsetError::EnforcedPathIsolation {
                repository: focus.repository.clone(),
            },
        )),
        _ => Ok(()),
    }
}

/// The untracked entries of the repository at `repository` (build outputs,
/// whether ignored or not) that a cut to `directories` would keep without
/// their being inside a kept directory: files directly in the repository's
/// root or in a directory leading to a kept one, which Git's cone keeps and
/// which may derive from any path of the repository. Sorted.
pub fn untracked_on_cone_levels(
    repository: &Path,
    directories: &[String],
) -> Result<Vec<String>, PrepareError> {
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(repository)
        .args(["ls-files", "--others", "--directory", "-z"])
        .reliable_output()
        .map_err(|error| io_error(format!("git ls-files in {}", repository.display()), error))?;
    if !output.status.success() {
        return Err(PrepareError::Contraction(format!(
            "git ls-files in {} failed: {}",
            repository.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        )));
    }
    let kept: BTreeSet<&str> = directories.iter().map(String::as_str).collect();
    let mut leading: BTreeSet<String> = BTreeSet::from([String::new()]);
    for dir in &kept {
        let mut ancestor = *dir;
        while let Some((parent, _)) = ancestor.rsplit_once('/') {
            leading.insert(parent.to_string());
            ancestor = parent;
        }
    }
    let mut found = Vec::new();
    for entry in output.stdout.split(|byte| *byte == 0).filter(|entry| !entry.is_empty()) {
        let entry = String::from_utf8_lossy(entry).into_owned();
        let path = entry.strip_suffix('/').unwrap_or(&entry);
        let inside_kept = kept.iter().any(|dir| {
            path == *dir || path.strip_prefix(dir).is_some_and(|rest| rest.starts_with('/'))
        });
        let parent = path.rsplit_once('/').map(|(parent, _)| parent).unwrap_or("");
        let is_file = !entry.ends_with('/');
        if !inside_kept && is_file && leading.contains(parent) {
            found.push(entry);
        }
    }
    found.sort();
    Ok(found)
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

/// The digest naming a remaining selection's contracted key: of the
/// remaining repositories alone (as before path subsets existed) or, with a
/// path focus, of both.
fn selection_digest(
    remaining: &[String],
    focus: Option<&ContractPathFocus>,
) -> Result<String, PrepareError> {
    let hex = match focus {
        None => ah_cache_algebra::digest::canonical_hex(&remaining),
        Some(focus) => ah_cache_algebra::digest::canonical_hex(&serde_json::json!({
            "remaining": remaining,
            "focus": { "repository": focus.repository, "prefixes": focus.prefixes },
        })),
    };
    hex.map(|hex| hex[..16.min(hex.len())].to_string())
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
    /// The record's path focus, with the directories the plan answered.
    focus: Option<PlannedFocus>,
}

/// A record's path focus as the preparation applies it.
#[derive(Clone, Debug)]
struct PlannedFocus {
    /// The repository.
    repository: String,
    /// The repository's path in the layout.
    path: String,
    /// The directories its sparse working tree holds: the prefixes and the
    /// build inputs the materializer's `plan` reports for them.
    directories: Vec<String>,
}

impl PlannedFocus {
    fn view(&self) -> ViewPathFocus {
        ViewPathFocus {
            repository: self.repository.clone(),
            directories: self.directories.clone(),
        }
    }

    fn contract_paths(&self) -> ContractPaths {
        ContractPaths {
            repository: self.repository.clone(),
            keep: self.directories.clone(),
        }
    }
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
        // A session that needs enforced isolation is never given part of a
        // repository (NSP-AREQ11): refused before anything is read or
        // prepared.
        refuse_enforced_path_focus(start.contraction, start.placement)?;
        let publication = self.state.publication(start.key)?.ok_or_else(|| {
            PrepareError::Contraction(format!(
                "starting point {} has no publication for {} / {}",
                start.key.starting_point, start.key.environment, start.key.reference
            ))
        })?;
        let record = start.contraction;
        let focus_request = record.focus.as_ref().map(|focus| PathSelection {
            repository: focus.repository.clone(),
            prefixes: focus.prefixes.clone(),
        });
        let mut expected = plan_path_contraction(
            &publication,
            &record.remaining_repositories,
            focus_request.as_ref(),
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
        let planned = if record.removed_repositories.is_empty() && record.focus.is_none() {
            None
        } else {
            Some(self.plan_remaining(&publication, &remaining, record.focus.as_ref()).await?)
        };
        let focus = planned.as_ref().and_then(|planned| planned.focus.clone());

        // Decide the artifact and the baseline the view is an instance of.
        let (baseline, artifact, cache_path) = if record.is_empty() {
            let artifact = self.recorded_artifact(&publication.artifact)?;
            (
                publication.baseline_id.clone(),
                artifact,
                CachePath::Unchanged,
            )
        } else {
            match self.contract_in_place(&publication, record, focus.as_ref())? {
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
                    let (baseline, artifact) = self
                        .contracted_baseline(
                            &publication,
                            &remaining,
                            record.focus.as_ref(),
                            planned,
                        )
                        .await?;
                    (baseline, artifact, CachePath::Rebuilt { reason })
                }
            }
        };

        // The artifact is exported here, on the host, and imported into the
        // instance's cache store by the finishing helper inside the branch
        // (WA3b), before the instance is published: under interpose the
        // branch is visible only to processes bound to it.
        let staging = tempfile::TempDir::new_in(self.state.root())
            .map_err(|error| io_error("stage the session's cache bundle", error))?;
        let delivery = self.export_for_delivery(&artifact, staging.path())?;
        let view = self.views.prepare(&SessionSubsetRequest {
            session_id: start.session_id.clone(),
            baseline_id: baseline.clone(),
            selection: remaining,
            placement: start.placement,
            backend: start.backend,
            host_os: start.host_os.clone(),
            fallback: None,
            focus: focus.as_ref().map(PlannedFocus::view),
            cache: Some(delivery),
        })?;
        drop(staging);
        let cache_dir = view.session_root().join(SESSION_CACHE_DIR);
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
            let contracted = self.contracted_key(
                key,
                &session.contraction.remaining_repositories,
                session.contraction.focus.as_ref(),
            )?;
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
        focus: Option<&PlannedFocus>,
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
        if let Some(focus) = focus {
            let described = self.backend.describe()?;
            if described.schema_version < CONTRACT_PATHS_SCHEMA_VERSION {
                return Ok(Err(format!(
                    "the backend {} reports cache-backend schema version {}, below {}, which \
                     cuts an artifact to a path subset; it is produced over the subset",
                    described.name, described.schema_version, CONTRACT_PATHS_SCHEMA_VERSION
                )));
            }
            let untracked =
                untracked_on_cone_levels(&baseline.root.join(&focus.path), &focus.directories)?;
            if !untracked.is_empty() {
                return Ok(Err(format!(
                    "the baseline's {} holds build outputs {untracked:?} beside the selected \
                     paths (in its root or a directory leading to them), which may derive from \
                     paths outside the subset; the subset is prepared on its own",
                    focus.repository
                )));
            }
        }
        let artifact = match self.backend.contract(ContractParams {
            artifact: publication.artifact.clone(),
            excluded: record.removed_repositories.clone(),
            paths: focus.map(PlannedFocus::contract_paths),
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
        if let Some(focus) = focus {
            // A cut must replace the focused repository's whole artifact: a
            // part (or, alone, the artifact) covering it that is the
            // publication's own uncut one is refused.
            let whole = publication.member_artifacts.get(&focus.repository);
            let covering: Vec<&str> = if artifact.parents.is_empty() {
                vec![artifact.identity.as_str()]
            } else {
                artifact
                    .parents
                    .iter()
                    .filter(|part| part.members.contains_key(&focus.repository))
                    .map(|part| part.identity.as_str())
                    .collect()
            };
            if whole.is_some_and(|whole| covering.contains(&whole.as_str())) {
                return Err(PrepareError::Backend(format!(
                    "contract of {} to {:?} of {} answered the repository's whole artifact {:?}",
                    publication.artifact, focus.directories, focus.repository, whole
                )));
            }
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
        focus: Option<&ContractPathFocus>,
    ) -> Result<RemainingPlan, PrepareError> {
        let snapshot = self.publication_snapshot(publication)?;
        let selection = Selection::Repositories {
            repositories: remaining.to_vec(),
        };
        let paths = focus.map(|focus| PathSelection {
            repository: focus.repository.clone(),
            prefixes: focus.prefixes.clone(),
        });
        let planned = self.plan_selection_with_paths(&selection, &snapshot, paths).await?;
        let focus = match (focus, &planned.plan.path_selection) {
            (None, _) => None,
            (Some(focus), Some(answered)) => {
                let repository = planned.plan.repository(&focus.repository).ok_or_else(|| {
                    PrepareError::Contraction(format!(
                        "the plan of the remaining selection does not hold {}",
                        focus.repository
                    ))
                })?;
                Some(PlannedFocus {
                    repository: focus.repository.clone(),
                    path: repository.path.clone(),
                    directories: answered.sparse_directories(),
                })
            }
            (Some(focus), None) => {
                return Err(PrepareError::Contraction(format!(
                    "the materializer's plan answered no path selection for {:?} of {}",
                    focus.prefixes, focus.repository
                )));
            }
        };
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
        Ok(RemainingPlan {
            snapshot,
            planned,
            focus,
        })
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
        // A contracted baseline exists for a removal or a path focus (NSP6),
        // as in `start_session`; the full selection has none.
        if !contraction.removed_repositories.is_empty() || contraction.focus.is_some() {
            let contracted = self.contracted_key(
                key,
                &contraction.remaining_repositories,
                contraction.focus.as_ref(),
            )?;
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
        focus: Option<&ContractPathFocus>,
    ) -> Result<UpdaterKey, PrepareError> {
        UpdaterKey::new(
            &key.workspace,
            &key.starting_point,
            &key.environment,
            &format!(
                "{CONTRACTED_REFERENCE_PREFIX}{}",
                selection_digest(remaining, focus)?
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
        focus: Option<&ContractPathFocus>,
        planned: &RemainingPlan,
    ) -> Result<(String, Artifact), PrepareError> {
        let Some(descriptor) = publication.descriptor.as_deref() else {
            return Err(PrepareError::Contraction(format!(
                "starting point {}'s publication predates contraction (it records no \
                 descriptor); prepare it again",
                publication.key.starting_point
            )));
        };
        let key = self.contracted_key(&publication.key, remaining, focus)?;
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
            if let Some(focus) = &planned.focus {
                // A path subset is prepared over the subset itself: the
                // freshly materialized repository becomes the same sparse
                // working tree the session's view holds, before anything is
                // produced or built from it.
                let repository = root.join(&focus.path);
                apply_focus(&root, &repository, &focus.view())?;
                verify_focus(&repository, &focus.view())?;
            }
        }
        let paths = planned.focus.as_ref().map(PlannedFocus::contract_paths);
        let (artifact, _) = self.produce(&descriptor, &described, &root, paths.as_ref()).await?;
        let artifact = self.complete(artifact, &described, &descriptor)?;
        self.register(&publication.key.starting_point, &described, &artifact)?;
        if !built_before {
            let built = self.views.build_baseline(&baseline, &descriptor, &root)?;
            self.views.publish_built_baseline(built)?;
        }
        Ok((baseline, artifact))
    }

    /// Export `artifact` into a bundle under `staging` for the finishing
    /// helper to import into the instance's cache store
    /// ([`import_session_cache`]).
    fn export_for_delivery(
        &self,
        artifact: &Artifact,
        staging: &Path,
    ) -> Result<CacheDelivery, PrepareError> {
        let bundle = staging.join("artifact.bundle");
        let exported = self.backend.export(ExportParams {
            artifacts: vec![artifact.identity.clone()],
            destination: bundle.to_string_lossy().into_owned(),
            delivery: None,
        })?;
        if exported.artifacts != [artifact.identity.clone()] {
            return Err(PrepareError::Backend(format!(
                "export of {} answered {:?}",
                artifact.identity, exported.artifacts
            )));
        }
        Ok(CacheDelivery {
            dir: SESSION_CACHE_DIR.to_string(),
            mode: self.backend.describe()?.mode.as_str().to_string(),
            bundle: PathBuf::from(exported.bundle),
            digest: exported.digest,
            identity: artifact.identity.clone(),
        })
    }
}

/// Import a delivered cache artifact into the session's cache store at
/// `cache_dir`, opened with the shipped backend of the delivery's mode: what
/// `ah agent workspace finish-subset` does inside the instance's branch. The
/// import must yield exactly the delivered artifact.
pub fn import_session_cache(
    cache_dir: &Path,
    delivery: &CacheDelivery,
) -> Result<(), PrepareError> {
    let mode: CacheMode = serde_json::from_value(serde_json::Value::String(delivery.mode.clone()))
        .map_err(|error| {
            PrepareError::Backend(format!("unknown cache mode {:?}: {error}", delivery.mode))
        })?;
    std::fs::create_dir_all(cache_dir)
        .map_err(|error| io_error(format!("create {}", cache_dir.display()), error))?;
    let session_backend = ShippedSessionBackends(mode).open(cache_dir)?;
    let imported = session_backend.import(ImportParams {
        bundle: delivery.bundle.to_string_lossy().into_owned(),
        digest: delivery.digest.clone(),
    })?;
    let identities: BTreeMap<&String, &Artifact> =
        imported.artifacts.iter().map(|a| (&a.identity, a)).collect();
    if identities.len() != 1 || !identities.contains_key(&delivery.identity) {
        return Err(PrepareError::Backend(format!(
            "the session's cache store imported {:?}, not exactly {}",
            identities.keys().collect::<Vec<_>>(),
            delivery.identity
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    //! # Mocks
    //!
    //! None. The missing-snapshot refusal test uses the real preparation
    //! state, the shipped composable backend and a session-subset store on a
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
    use ah_session_subset::SessionSubsetStore;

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
        let views = SessionSubsetStore::new(state.subsets_dir(), None).expect("views");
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
            focus: None,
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

    /// A publication of the monorepo `mono` and the repository `lib`, by a
    /// backend of `mode`, optionally of a definition focused on `focus`.
    fn mono_publication(mode: CacheMode, focus: Option<&[&str]>) -> Publication {
        Publication {
            key: UpdaterKey::new("ws_01JC0000000000000000000000", "mono", "linux", "tracked")
                .expect("key"),
            tenant: "org".to_string(),
            baseline_id: "baseline".to_string(),
            cache_key: "cache-key".to_string(),
            closure: vec!["lib".to_string(), "mono".to_string()],
            artifact: "artifact".to_string(),
            member_artifacts: if mode == CacheMode::Composable {
                BTreeMap::from([
                    ("lib".to_string(), "artifact-lib".to_string()),
                    ("mono".to_string(), "artifact-mono".to_string()),
                ])
            } else {
                BTreeMap::new()
            },
            backend: RecordedBackend {
                name: "b".to_string(),
                version: "1".to_string(),
                mode,
            },
            stamp: PreparationStamp {
                definition_digest: "definition".to_string(),
                materializer: "unused@0".to_string(),
                commit_map: BTreeMap::new(),
                tracked_heads: BTreeMap::new(),
            },
            snapshot_id: None,
            descriptor: None,
            focus: focus.map(|prefixes| crate::resolve::PathFocus {
                repository: "mono".to_string(),
                prefixes: prefixes.iter().map(|p| p.to_string()).collect(),
                isolation: FOCUS_ONLY.to_string(),
            }),
        }
    }

    fn paths(prefixes: &[&str]) -> PathSelection {
        PathSelection {
            repository: "mono".to_string(),
            prefixes: prefixes.iter().map(|p| p.to_string()).collect(),
        }
    }

    fn both() -> Vec<String> {
        vec!["lib".to_string(), "mono".to_string()]
    }

    /// NSP6: a focused record is focus-only, needs no reason, removes no
    /// artifact with a composable backend and rebuilds the publication's
    /// artifact with a whole-workspace one; a definition's focus applies by
    /// default and a session's focus must lie within it.
    #[test]
    fn path_contraction_records_a_focus_only_subset() {
        let composable = mono_publication(CacheMode::Composable, None);
        let record = plan_path_contraction(&composable, &both(), Some(&paths(&["b/", "a"])), None)
            .expect("focused");
        let focus = record.focus.clone().expect("focus");
        assert_eq!(focus.prefixes, ["a", "b"], "trimmed and sorted");
        assert_eq!(focus.isolation, FOCUS_ONLY);
        assert!(record.removed_artifacts.is_empty() && record.rebuilt_artifacts.is_empty());
        assert!(!record.is_empty());
        assert!(plan_contraction(&composable, &both(), None).unwrap().is_empty());

        let whole = mono_publication(CacheMode::WholeWorkspace, None);
        let record = plan_path_contraction(&whole, &both(), Some(&paths(&["a"])), None).unwrap();
        assert_eq!(record.rebuilt_artifacts, ["artifact"]);

        // A focus on a repository the session does not keep is refused.
        let error = plan_path_contraction(
            &composable,
            &["lib".to_string()],
            Some(&paths(&["a"])),
            Some("not admissible on mono"),
        )
        .expect_err("refused");
        assert!(error.to_string().contains("does not keep"), "{error}");

        // A definition's focus applies by default, and narrows only.
        let defined = mono_publication(CacheMode::Composable, Some(&["packages"]));
        let record = plan_contraction(&defined, &both(), None).unwrap();
        assert_eq!(
            record.focus.expect("the definition's focus").prefixes,
            ["packages"]
        );
        assert!(
            plan_path_contraction(&defined, &both(), Some(&paths(&["packages/a"])), None).is_ok()
        );
        let error = plan_path_contraction(&defined, &both(), Some(&paths(&["libs"])), None)
            .expect_err("widening refused");
        assert!(error.to_string().contains("must lie within"), "{error}");
        // Removing the focused repository drops the definition's focus.
        let record =
            plan_contraction(&defined, &["lib".to_string()], Some("not admissible")).unwrap();
        assert_eq!(record.focus, None);
    }

    /// NSP6: a hosted session's path focus is refused before anything is
    /// read (the state here holds no publication at all), naming NSP-AREQ11.
    #[test]
    fn a_hosted_path_focus_is_refused_first() {
        let record = plan_path_contraction(
            &mono_publication(CacheMode::Composable, None),
            &both(),
            Some(&paths(&["a"])),
            None,
        )
        .unwrap();
        let error =
            refuse_enforced_path_focus(&record, ExecutorPlacement::Hosted).expect_err("refused");
        assert!(error.to_string().contains("NSP-AREQ11"), "{error}");
        assert!(refuse_enforced_path_focus(&record, ExecutorPlacement::Developer).is_ok());
        let mut enforced = record.clone();
        enforced.focus.as_mut().unwrap().isolation = "enforced".to_string();
        assert!(refuse_enforced_path_focus(&enforced, ExecutorPlacement::Developer).is_err());
    }

    /// NSP6: untracked files the cone keeps beside the selected paths are
    /// found; untracked content inside a kept directory or outside the cone
    /// is not.
    #[test]
    fn untracked_files_on_cone_levels_are_found() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path();
        let git = |args: &[&str]| {
            let output = std::process::Command::new("git")
                .arg("-C")
                .arg(repo)
                .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
                .args(args)
                .reliable_output()
                .unwrap();
            assert!(output.status.success(), "{args:?}: {output:?}");
        };
        git(&["init", "-q"]);
        for (path, text) in [
            ("Cargo.toml", "x"),
            ("packages/a/src.txt", "a"),
            ("packages/b/src.txt", "b"),
            (".gitignore", "target/\n"),
        ] {
            std::fs::create_dir_all(repo.join(path).parent().unwrap()).unwrap();
            std::fs::write(repo.join(path), text).unwrap();
        }
        git(&["add", "."]);
        git(&["commit", "-q", "-m", "f"]);
        let keep = vec!["packages/a".to_string()];
        assert!(untracked_on_cone_levels(repo, &keep).unwrap().is_empty());
        for path in [
            "packages/a/target/out",
            "packages/b/target/out",
            "target/all",
        ] {
            std::fs::create_dir_all(repo.join(path).parent().unwrap()).unwrap();
            std::fs::write(repo.join(path), "out").unwrap();
        }
        assert!(
            untracked_on_cone_levels(repo, &keep).unwrap().is_empty(),
            "outputs inside a kept directory or in directories outside the cone"
        );
        std::fs::write(repo.join("combined.txt"), "all").unwrap();
        std::fs::write(repo.join("packages/summary.txt"), "all").unwrap();
        assert_eq!(
            untracked_on_cone_levels(repo, &keep).unwrap(),
            ["combined.txt", "packages/summary.txt"]
        );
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
