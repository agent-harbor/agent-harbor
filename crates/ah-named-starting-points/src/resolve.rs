// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Resolving a definition to WA3's starting-point descriptor
//! (`specs/Named-Starting-Points.md` § "Definition" → "Resolution to the
//! descriptor").
//!
//! Everything about the workspace comes from the materializer's operations
//! through the production preparer, never from reading the membership here:
//! `describe` gives the materializer's version and schema version, `plan`
//! with no project gives the catalog an external subset is looked up in, and
//! `plan` of the selection gives the closure and commit map. The resolution
//! snapshot is the caller's: a CLI in a checkout resolves (fetches) one, a
//! server plans from the snapshot its preparer recorded for the enrolled
//! commit and never fetches.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use ah_domain_types::workspace_starting_point::{
    DescriptorKeyInputs, DescriptorMaterializer, DescriptorPlatform, DescriptorRecipe,
    DescriptorRepository, DescriptorSource, IncidentalPaths, WorkspaceStartingPointDescriptor,
};
use ah_project_materializer::ProjectMaterializerError;
use ah_project_materializer::ProjectMaterializerPreparer;
use ah_project_materializer::protocol::{
    PROTOCOL_VERSION, PathSelection, Plan, ResolutionSnapshot,
};
use serde::{Deserialize, Serialize};

use crate::definition::{CacheMode, FOCUS_ONLY, Selection, StartingPointDefinition};

/// The focus of a path-prefix selection, reported beside the descriptor. It
/// is not part of the descriptor: the prepared baseline holds the whole
/// repository (NSP-AREQ11).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PathFocus {
    /// The repository.
    pub repository: String,
    /// The prefixes.
    pub prefixes: Vec<String>,
    /// Always `focus-only` in version 1.
    pub isolation: String,
}

/// A definition resolved against a snapshot.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NamedStartingPointResolution {
    /// The definition's name.
    pub name: String,
    /// The definition's content digest
    /// ([`StartingPointDefinition::content_digest`]).
    pub definition_digest: String,
    /// The descriptor.
    pub descriptor: WorkspaceStartingPointDescriptor,
    /// Its cache key.
    pub cache_key: String,
    /// The repositories the plan selected (before the dependency closure).
    pub selected: Vec<String>,
    /// The focus of a path-prefix selection.
    pub focus: Option<PathFocus>,
    /// The cache algebra mode.
    pub cache_mode: CacheMode,
    /// The tracked refs kept warm: repository id → branches. The
    /// definition's `track`, else the plan's `track` of each closure
    /// repository.
    pub tracked_refs: BTreeMap<String, Vec<String>>,
    /// Each closure repository's URL, where tracked refs are read.
    pub repository_urls: BTreeMap<String, String>,
    /// The snapshot planned from.
    pub snapshot_id: String,
}

/// Why a definition could not be resolved.
#[derive(Debug)]
pub enum ResolveError {
    /// The subset name is not in the materializer's catalog.
    UnknownSubset {
        /// The name.
        name: String,
        /// The names the catalog defines.
        available: Vec<String>,
    },
    /// Selected repositories that no project of the catalog holds.
    UnknownRepositories {
        /// The ids.
        repositories: Vec<String>,
        /// The repositories the catalog's projects hold.
        available: Vec<String>,
    },
    /// The materializer or preparer refused or failed.
    Materializer(ProjectMaterializerError),
    /// The plan does not carry what the request asked for.
    Inconsistent(String),
}

impl fmt::Display for ResolveError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ResolveError::UnknownSubset { name, available } => write!(
                f,
                "subset {name:?} is not defined by the workspace (available: {})",
                available.join(", ")
            ),
            ResolveError::UnknownRepositories {
                repositories,
                available,
            } => write!(
                f,
                "repositories {} are not members of any project of the workspace (members: {})",
                repositories.join(", "),
                available.join(", ")
            ),
            ResolveError::Materializer(error) => write!(f, "{error}"),
            ResolveError::Inconsistent(why) => write!(f, "{why}"),
        }
    }
}

impl std::error::Error for ResolveError {}

impl From<ProjectMaterializerError> for ResolveError {
    fn from(error: ProjectMaterializerError) -> Self {
        ResolveError::Materializer(error)
    }
}

/// The plan request a selection maps to, given the catalog.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlanRequest {
    /// The projects.
    pub projects: Vec<String>,
    /// The repository subset.
    pub repositories: Option<Vec<String>>,
    /// The path selection.
    pub paths: Option<PathSelection>,
}

/// Map `selection` to a plan request over `catalog` (the catalog of a plan
/// that selected no project).
pub fn plan_request(selection: &Selection, catalog: &Plan) -> Result<PlanRequest, ResolveError> {
    let by_repositories = |ids: &[String]| -> Result<(Vec<String>, Vec<String>), ResolveError> {
        let mut projects = BTreeSet::new();
        let mut held = BTreeSet::new();
        for project in &catalog.catalog {
            for member in &project.repositories {
                held.insert(member.clone());
                if ids.contains(member) {
                    projects.insert(project.name.clone());
                }
            }
        }
        let missing: Vec<String> = ids.iter().filter(|id| !held.contains(*id)).cloned().collect();
        if !missing.is_empty() {
            return Err(ResolveError::UnknownRepositories {
                repositories: missing,
                available: held.into_iter().collect(),
            });
        }
        Ok((projects.into_iter().collect(), ids.to_vec()))
    };
    match selection {
        Selection::Subset { name } => {
            if !catalog.catalog.iter().any(|project| &project.name == name) {
                return Err(ResolveError::UnknownSubset {
                    name: name.clone(),
                    available: catalog.catalog.iter().map(|p| p.name.clone()).collect(),
                });
            }
            Ok(PlanRequest {
                projects: vec![name.clone()],
                repositories: None,
                paths: None,
            })
        }
        Selection::Repositories { repositories } => {
            let (projects, repositories) = by_repositories(repositories)?;
            Ok(PlanRequest {
                projects,
                repositories: Some(repositories),
                paths: None,
            })
        }
        Selection::Paths {
            repository,
            prefixes,
        } => {
            let (projects, repositories) = by_repositories(std::slice::from_ref(repository))?;
            Ok(PlanRequest {
                projects,
                repositories: Some(repositories),
                paths: Some(PathSelection {
                    repository: repository.clone(),
                    prefixes: prefixes.clone(),
                }),
            })
        }
    }
}

/// Resolve `definition` against `snapshot` with `preparer` (a preparer of
/// the definition's materializer) for `tenant`.
pub async fn resolve_definition(
    definition: &StartingPointDefinition,
    preparer: &ProjectMaterializerPreparer,
    snapshot: &ResolutionSnapshot,
    tenant: &str,
) -> Result<NamedStartingPointResolution, ResolveError> {
    let described = preparer.describe().await?;
    let catalog = preparer.plan(snapshot, &[], None).await?.plan;
    let request = plan_request(&definition.selection, &catalog)?;
    let plan = preparer
        .plan_with_paths(
            snapshot,
            &request.projects,
            request.repositories.as_deref(),
            request.paths.as_ref(),
        )
        .await?
        .plan;

    let focus = match (&request.paths, &plan.path_selection) {
        (None, None) => None,
        (Some(_), Some(planned)) => Some(PathFocus {
            repository: planned.repository.clone(),
            prefixes: planned.prefixes.clone(),
            isolation: FOCUS_ONLY.to_string(),
        }),
        (requested, planned) => {
            return Err(ResolveError::Inconsistent(format!(
                "the plan's path selection {planned:?} does not answer the request {requested:?}"
            )));
        }
    };

    let commit_map: BTreeMap<String, DescriptorRepository> = plan
        .repositories
        .iter()
        .map(|repo| {
            (
                repo.id.clone(),
                DescriptorRepository {
                    commit: repo.commit.clone(),
                    path: repo.path.clone(),
                },
            )
        })
        .collect();
    let mut closure: Vec<String> = commit_map.keys().cloned().collect();
    closure.sort();
    let descriptor = WorkspaceStartingPointDescriptor {
        tenant: tenant.to_string(),
        inputs: DescriptorKeyInputs {
            source: DescriptorSource {
                workspace: definition.workspace.clone(),
                commit: snapshot.source.commit.clone(),
            },
            commit_map,
            closure,
            materializer: DescriptorMaterializer {
                id: definition.materializer.clone(),
                version: described.result.version.clone(),
                protocol_version: PROTOCOL_VERSION,
            },
            recipe: DescriptorRecipe {
                commands: definition.recipe.commands.clone(),
                environment: definition.recipe.environment.clone(),
            },
            platform: DescriptorPlatform::host(definition.recipe.toolchain.clone()),
        },
        incidental: IncidentalPaths {
            source_checkout: None,
            preparer_cache: Some(preparer.cache_dir()),
            materializer_executable: None,
        },
    };

    let selected: Vec<String> = match &request.repositories {
        Some(repositories) => repositories.clone(),
        None => plan
            .repositories
            .iter()
            .filter(|repo| {
                repo.reasons.iter().any(|reason| {
                    matches!(
                        reason,
                        ah_project_materializer::protocol::ClosureReason::Project { .. }
                    )
                })
            })
            .map(|repo| repo.id.clone())
            .collect(),
    };
    let tracked_refs = match &definition.track {
        Some(declared) => {
            let outside: Vec<&String> =
                declared.keys().filter(|id| plan.repository(id).is_none()).collect();
            if !outside.is_empty() {
                return Err(ResolveError::Inconsistent(format!(
                    "track names repositories outside the starting point's closure: {outside:?}"
                )));
            }
            declared.clone()
        }
        None => plan
            .repositories
            .iter()
            .filter(|repo| !repo.track.is_empty())
            .map(|repo| (repo.id.clone(), repo.track.clone()))
            .collect(),
    };
    let repository_urls = plan
        .repositories
        .iter()
        .map(|repo| (repo.id.clone(), repo.url.clone()))
        .collect();
    Ok(NamedStartingPointResolution {
        name: definition.name.clone(),
        definition_digest: definition.content_digest(),
        cache_key: descriptor.cache_key(),
        descriptor,
        selected,
        focus,
        cache_mode: definition.cache_mode,
        tracked_refs,
        repository_urls,
        snapshot_id: snapshot.id.clone(),
    })
}
