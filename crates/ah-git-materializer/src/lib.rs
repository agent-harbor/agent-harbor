// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The plain Git project materializer: the reference implementation of the
//! project materializer protocol (`specs/Workspace-Repositories.md`
//! §"Project materializer protocol", "Plain Git adapter").
//!
//! Membership is a TOML file in the workspace source repository
//! ([`membership`]). The operations:
//!
//! - `describe` reports the protocol version, platforms, capabilities and the
//!   configuration schema (`membership-path`).
//! - `resolve` fetches the source revision into a bare repository in the
//!   preparer-owned cache, reads the membership file at that commit, fetches
//!   every member repository's ref into its own bare cache repository and
//!   pins it to a commit. It also records the branches each repository
//!   tracks for the workspace event feed (its `track`, else
//!   [`default_track`]). Nothing outside the cache is written.
//! - `plan` is a pure function of the snapshot: the closure of the selected
//!   projects (or repository subset) under `depends-on`, with the reason for
//!   each repository.
//! - `materialize` clones each repository into the destination (self-contained
//!   clones: no alternates, no hard links) and checks out the pinned commit,
//!   detached; it reports the commits, layout, dependency links and evidence.
//!
//! Everything is also usable as a library through [`GitMaterializer`], which
//! implements [`ProjectMaterializerAdapter`].

pub mod git;
pub mod membership;

use ah_project_materializer::adapter::ProjectMaterializerAdapter;
use ah_project_materializer::canonical::snapshot_id;
use ah_project_materializer::capability;
use ah_project_materializer::protocol::{
    CatalogProject, ClosureReason, DependencyLink, DescribeParams, DescribeResult,
    EVIDENCE_GIT_HEAD, ErrorCode, Evidence, MaterializeParams, MaterializeResult,
    MaterializedRepository, PathIsolation, PathSelection, Plan, PlanParams, PlannedPathSelection,
    PlannedRepository, ProtocolError, RequiredCredential, ResolutionSnapshot, ResolveParams,
    ResolveResult, ResolvedSource, SCHEMA_VERSION, SUPPORTED_PROTOCOL_VERSIONS,
};
use ah_project_materializer::track::check_tracked_branch;
use ah_project_materializer::validate::classify_path;
use membership::{DEFAULT_MEMBERSHIP_PATH, Membership};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::{Path, PathBuf};

/// The name `describe` reports, and the snapshot's `materializer`.
pub const NAME: &str = "plain-git";

/// The adapter's configuration.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct GitMaterializerConfig {
    /// The membership file's path in the source repository.
    #[serde(default = "default_membership_path")]
    pub membership_path: String,
}

fn default_membership_path() -> String {
    DEFAULT_MEMBERSHIP_PATH.to_string()
}

impl Default for GitMaterializerConfig {
    fn default() -> Self {
        Self {
            membership_path: default_membership_path(),
        }
    }
}

/// The JSON Schema of [`GitMaterializerConfig`], as `describe` publishes it.
pub fn config_schema() -> Value {
    json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "type": "object",
        "properties": {
            "membership-path": {
                "description": "Path of the membership TOML file in the workspace source repository.",
                "type": "string",
                "minLength": 1
            }
        },
        "additionalProperties": false
    })
}

/// What `resolve` pins, as the snapshot's `data`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SnapshotData {
    /// The membership file's path.
    pub membership_path: String,
    /// The parsed membership at the source commit.
    pub membership: Membership,
    /// Every repository's pinned commit.
    pub pins: BTreeMap<String, String>,
    /// Every repository's tracked branches, as `resolve` found them: the
    /// declared `track`, else the default [`default_track`] derived from the
    /// remote. Absent from snapshots recorded before tracked branches existed;
    /// `plan` then reports the declared `track`, or nothing.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub track: BTreeMap<String, Vec<String>>,
    /// Every repository's directories at its pinned commit, sorted, against
    /// which `plan` checks path-prefix selections as a pure function of the
    /// snapshot (schema version 2). Absent from snapshots recorded before
    /// path-prefix selections existed; such a snapshot is refused for a
    /// path-prefix plan.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub directories: BTreeMap<String, Vec<String>>,
}

/// The plain Git adapter.
#[derive(Clone, Debug, Default)]
pub struct GitMaterializer;

fn config_of(config: &Value) -> Result<GitMaterializerConfig, ProtocolError> {
    serde_json::from_value(config.clone())
        .map_err(|e| ProtocolError::new(ErrorCode::InvalidConfiguration, e.to_string()))
}

fn data_of(snapshot: &ResolutionSnapshot) -> Result<SnapshotData, ProtocolError> {
    if snapshot.materializer != NAME {
        return Err(ProtocolError::new(
            ErrorCode::InvalidRequest,
            format!(
                "the snapshot was made by {}, not {NAME}",
                snapshot.materializer
            ),
        ));
    }
    serde_json::from_value(snapshot.data.clone())
        .map_err(|e| ProtocolError::new(ErrorCode::InvalidRequest, format!("snapshot data: {e}")))
}

/// The cache bare repository for `url` under `cache_dir`, in the sub-directory
/// `kind`. Public so another adapter that fetches the same way (the Reprobuild
/// adapter) names its cache repositories identically.
pub fn cache_repo(cache_dir: &Path, kind: &str, url: &str) -> PathBuf {
    let digest = ah_project_materializer::canonical::sha256_address(url.as_bytes());
    cache_dir.join(kind).join(format!("{}.git", &digest["sha256:".len()..][..32]))
}

/// Every protocol error of the adapter leaves through here. What an error
/// quotes from the configuration, the request or the snapshot may be a
/// repository URL, or a URL written where a project, repository or path
/// belongs: none reaches the preparer with its user information (#664). The
/// library functions (`git`, `membership`) redact at their source as well,
/// for their other callers.
impl ProjectMaterializerAdapter for GitMaterializer {
    fn describe(
        &self,
        config: &Value,
        params: DescribeParams,
    ) -> Result<DescribeResult, ProtocolError> {
        self.describe_unredacted(config, params).map_err(redacted)
    }

    fn resolve(
        &self,
        config: &Value,
        params: ResolveParams,
    ) -> Result<ResolveResult, ProtocolError> {
        self.resolve_unredacted(config, params).map_err(redacted)
    }

    fn plan(&self, config: &Value, params: PlanParams) -> Result<Plan, ProtocolError> {
        self.plan_unredacted(config, params).map_err(redacted)
    }

    fn materialize(
        &self,
        config: &Value,
        params: MaterializeParams,
    ) -> Result<MaterializeResult, ProtocolError> {
        self.materialize_unredacted(config, params).map_err(redacted)
    }
}

/// `error` with the user information of every URL its message quotes
/// removed ([`git::redact_userinfo`]).
fn redacted(mut error: ProtocolError) -> ProtocolError {
    error.message = git::redact_userinfo(&error.message, &[]);
    error
}

impl GitMaterializer {
    fn describe_unredacted(
        &self,
        config: &Value,
        _params: DescribeParams,
    ) -> Result<DescribeResult, ProtocolError> {
        config_of(config)?;
        Ok(DescribeResult {
            name: NAME.to_string(),
            version: env!("CARGO_PKG_VERSION").to_string(),
            protocol_versions: SUPPORTED_PROTOCOL_VERSIONS.to_vec(),
            platforms: vec![
                "linux".to_string(),
                "macos".to_string(),
                "windows".to_string(),
            ],
            capabilities: vec![
                capability::NETWORK_FETCH.to_string(),
                capability::CREDENTIALS_REPOSITORY.to_string(),
            ],
            config_schema: config_schema(),
            schema_version: Some(SCHEMA_VERSION),
        })
    }

    fn resolve_unredacted(
        &self,
        config: &Value,
        params: ResolveParams,
    ) -> Result<ResolveResult, ProtocolError> {
        let config = config_of(config)?;
        let cache_dir = PathBuf::from(&params.cache_dir);
        if !cache_dir.is_absolute() {
            return Err(ProtocolError::new(
                ErrorCode::InvalidRequest,
                "cache_dir must be absolute",
            ));
        }
        let failed = |e: String| ProtocolError::new(ErrorCode::ResolveFailed, e);
        let source_cache = cache_repo(&cache_dir, "sources", &params.source.repository);
        let commit = git::fetch_pin(
            &source_cache,
            &params.source.repository,
            &params.source.revision,
        )
        .map_err(failed)?;
        let text =
            git::show_file(&source_cache, &commit, &config.membership_path).map_err(|e| {
                ProtocolError::new(
                    ErrorCode::InvalidMembership,
                    format!("cannot read {} at {commit}: {e}", config.membership_path),
                )
            })?;
        let membership = Membership::parse(&text)
            .map_err(|e| ProtocolError::new(ErrorCode::InvalidMembership, e))?;
        let mut pins = BTreeMap::new();
        let mut track = BTreeMap::new();
        let mut directories = BTreeMap::new();
        for (id, repo) in &membership.repositories {
            let bare = cache_repo(&cache_dir, "repositories", &repo.url);
            let pinned = git::fetch_pin(&bare, &repo.url, &repo.git_ref)
                .map_err(|e| failed(format!("repository {id}: {e}")))?;
            directories.insert(
                id.clone(),
                git::tree_directories(&bare, &pinned)
                    .map_err(|e| failed(format!("repository {id}: {e}")))?,
            );
            pins.insert(id.clone(), pinned);
            let tracked = match &repo.track {
                Some(declared) => declared.clone(),
                None => default_track(&bare, &repo.url, &repo.git_ref)
                    .map_err(|e| failed(format!("repository {id}: {e}")))?,
            };
            track.insert(id.clone(), tracked);
        }
        let data = SnapshotData {
            membership_path: config.membership_path,
            membership,
            pins,
            track,
            directories,
        };
        let data = serde_json::to_value(&data).expect("snapshot data serializes");
        let source = ResolvedSource {
            repository: params.source.repository,
            revision: params.source.revision,
            commit,
        };
        Ok(ResolveResult {
            snapshot: ResolutionSnapshot {
                id: snapshot_id(NAME, &source, &data),
                materializer: NAME.to_string(),
                source,
                data,
            },
        })
    }

    fn plan_unredacted(&self, config: &Value, params: PlanParams) -> Result<Plan, ProtocolError> {
        config_of(config)?;
        let data = data_of(&params.snapshot)?;
        plan_from(
            &data,
            &params.snapshot.id,
            &params.projects,
            params.repositories.as_deref(),
            params.paths.as_ref(),
        )
    }

    fn materialize_unredacted(
        &self,
        config: &Value,
        params: MaterializeParams,
    ) -> Result<MaterializeResult, ProtocolError> {
        config_of(config)?;
        let failed = |e: String| ProtocolError::new(ErrorCode::MaterializeFailed, e);
        let destination = PathBuf::from(&params.destination);
        if !destination.is_absolute() || !destination.is_dir() {
            return Err(failed(format!(
                "the destination {} must be an existing absolute directory",
                destination.display()
            )));
        }
        let mut repositories = Vec::new();
        let mut evidence = Vec::new();
        for repo in &params.plan.repositories {
            let target = destination.join(&repo.path);
            if target.exists() {
                return Err(failed(format!(
                    "{} already exists in the destination",
                    repo.path
                )));
            }
            git::clone_at(&repo.url, &repo.commit, &target)
                .map_err(|e| failed(format!("repository {}: {e}", repo.id)))?;
            let (head, tree) = git::head_and_tree(&target)
                .map_err(|e| failed(format!("repository {}: {e}", repo.id)))?;
            repositories.push(MaterializedRepository {
                id: repo.id.clone(),
                path: repo.path.clone(),
                commit: head.clone(),
            });
            evidence.push(Evidence {
                repository: repo.id.clone(),
                kind: EVIDENCE_GIT_HEAD.to_string(),
                head,
                tree,
            });
        }
        let dependency_links = params
            .plan
            .repositories
            .iter()
            .flat_map(|repo| {
                repo.depends_on.iter().map(move |dependency| DependencyLink {
                    from: repo.id.clone(),
                    to: dependency.clone(),
                })
            })
            .collect();
        Ok(MaterializeResult {
            repositories,
            dependency_links,
            evidence,
        })
    }
}

/// The branches a repository without a declared `track` follows
/// (`specs/Workspace-Repositories.md` §"Tracked branches"): its `ref` when the
/// remote has it as a branch (`refs/heads/<ref>`), the branch the remote's
/// `HEAD` names when `ref` is absent (`HEAD`), and nothing for a tag or a
/// commit. `bare` is the repository's cache, where `git ls-remote` runs.
pub fn default_track(bare: &Path, url: &str, git_ref: &str) -> Result<Vec<String>, String> {
    let branch = if git_ref == "HEAD" {
        git::remote_head_branch(bare, url)?
    } else {
        let name = git_ref.strip_prefix("refs/heads/").unwrap_or(git_ref);
        // A full ref of another namespace (`refs/tags/…`) or a commit ID is
        // not a branch; neither passes the branch-name check below.
        let candidate = check_tracked_branch(name).is_ok() && !git::is_full_object_id(name);
        if candidate && git::remote_has_branch(bare, url, name)? {
            Some(name.to_string())
        } else {
            None
        }
    };
    // A remote `HEAD` naming a branch the feed could not follow (it would
    // fail the same check a declared entry does) is not followed.
    Ok(branch.into_iter().filter(|b| check_tracked_branch(b).is_ok()).collect())
}

/// The plan of `projects` (narrowed to `subset`, with the path selection
/// `paths`) over a snapshot's data: a pure function.
pub fn plan_from(
    data: &SnapshotData,
    snapshot_id: &str,
    projects: &[String],
    subset: Option<&[String]>,
    paths: Option<&PathSelection>,
) -> Result<Plan, ProtocolError> {
    let membership = &data.membership;
    membership
        .check()
        .map_err(|e| ProtocolError::new(ErrorCode::InvalidMembership, e))?;
    for project in projects {
        if !membership.projects.contains_key(project) {
            return Err(ProtocolError::new(
                ErrorCode::UnknownProject,
                format!(
                    "project {project} is not defined (defined: {:?})",
                    membership.projects.keys().collect::<Vec<_>>()
                ),
            ));
        }
    }
    let members: BTreeSet<&str> = projects
        .iter()
        .flat_map(|project| membership.projects[project].repositories.iter().map(String::as_str))
        .collect();

    let mut reasons: BTreeMap<String, BTreeSet<ClosureReason>> = BTreeMap::new();
    let mut queue: VecDeque<String> = VecDeque::new();
    match subset {
        Some(subset) => {
            for id in subset {
                if !members.contains(id.as_str()) {
                    return Err(ProtocolError::new(
                        ErrorCode::UnknownRepository,
                        format!("repository {id} is not a member of the selected projects"),
                    ));
                }
                reasons.entry(id.clone()).or_default().insert(ClosureReason::Selected);
                queue.push_back(id.clone());
            }
        }
        None => {
            for project in projects {
                for id in &membership.projects[project].repositories {
                    reasons.entry(id.clone()).or_default().insert(ClosureReason::Project {
                        project: project.clone(),
                    });
                    queue.push_back(id.clone());
                }
            }
        }
    }
    let path_selection = match paths {
        None => None,
        Some(paths) => Some(path_selection(data, &members, subset, paths)?),
    };
    let mut seen: BTreeSet<String> = queue.iter().cloned().collect();
    while let Some(id) = queue.pop_front() {
        for dependency in &membership.repositories[&id].depends_on {
            reasons
                .entry(dependency.clone())
                .or_default()
                .insert(ClosureReason::Dependency { of: id.clone() });
            if seen.insert(dependency.clone()) {
                queue.push_back(dependency.clone());
            }
        }
    }

    let mut repositories = Vec::new();
    let mut credentials: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (id, why) in reasons {
        let entry = &membership.repositories[&id];
        let commit = data.pins.get(&id).cloned().ok_or_else(|| {
            ProtocolError::new(
                ErrorCode::InvalidRequest,
                format!("the snapshot pins no commit for {id}"),
            )
        })?;
        if let Some(credential) = &entry.credential {
            credentials.entry(credential.clone()).or_default().push(id.clone());
        }
        repositories.push(PlannedRepository {
            id: id.clone(),
            path: entry.path.clone(),
            url: entry.url.clone(),
            git_ref: Some(entry.git_ref.clone()),
            commit,
            depends_on: entry.depends_on.clone(),
            reasons: why.into_iter().collect(),
            credential: entry.credential.clone(),
            // What `resolve` recorded; a snapshot that predates tracked
            // branches reports the declared `track`, or nothing.
            track: data.track.get(&id).or(entry.track.as_ref()).cloned().unwrap_or_default(),
        });
    }
    let mut required_capabilities = vec![capability::NETWORK_FETCH.to_string()];
    if !credentials.is_empty() {
        required_capabilities.push(capability::CREDENTIALS_REPOSITORY.to_string());
    }
    Ok(Plan {
        snapshot_id: snapshot_id.to_string(),
        projects: projects.to_vec(),
        catalog: membership
            .projects
            .iter()
            .map(|(name, project)| CatalogProject {
                name: name.clone(),
                description: project.description.clone(),
                repositories: project.repositories.clone(),
            })
            .collect(),
        repositories,
        build_inputs: Vec::new(),
        required_credentials: credentials
            .into_iter()
            .map(|(reference, repositories)| RequiredCredential {
                reference,
                repositories,
            })
            .collect(),
        required_capabilities,
        path_selection,
    })
}

/// Check a path-prefix selection (`specs/Workspace-Repositories.md`
/// § "Path-prefix selections"): its repository is in the selection, and every
/// prefix names a directory of that repository at the pinned commit. The
/// answer is focus-only (Named Starting Points, NSP-AREQ11): the closure is
/// not narrowed, and the whole repository is materialized.
fn path_selection(
    data: &SnapshotData,
    members: &BTreeSet<&str>,
    subset: Option<&[String]>,
    paths: &PathSelection,
) -> Result<PlannedPathSelection, ProtocolError> {
    let repository = paths.repository.as_str();
    let selected = match subset {
        Some(subset) => subset.iter().any(|id| id == repository),
        None => members.contains(repository),
    };
    if !selected {
        return Err(ProtocolError::new(
            ErrorCode::UnknownRepository,
            format!("the path selection's repository {repository} is not in the selection"),
        ));
    }
    if paths.prefixes.is_empty() {
        return Err(ProtocolError::new(
            ErrorCode::InvalidRequest,
            "the path selection names no prefix",
        ));
    }
    let Some(directories) = data.directories.get(repository) else {
        return Err(ProtocolError::new(
            ErrorCode::InvalidRequest,
            format!(
                "the snapshot records no directories of {repository}: it predates path-prefix \
                 selections (schema version 2); resolve the workspace again"
            ),
        ));
    };
    for prefix in &paths.prefixes {
        let normalized = prefix.strip_suffix('/').unwrap_or(prefix);
        if let Err((class, why)) = classify_path(normalized) {
            return Err(ProtocolError::new(
                ErrorCode::InvalidRequest,
                format!(
                    "prefix {prefix:?} of {repository} is not a path inside it ({class}: {why})"
                ),
            ));
        }
        if directories.binary_search_by(|d| d.as_str().cmp(normalized)).is_err() {
            let commit = data.pins.get(repository).map(String::as_str).unwrap_or("?");
            return Err(ProtocolError::new(
                ErrorCode::UnknownPath,
                format!(
                    "prefix {prefix:?} names no directory of repository {repository} at commit \
                     {commit}"
                ),
            ));
        }
    }
    let declared = data.membership.repositories.get(repository).map(|entry| &entry.path_inputs);
    let inputs = match declared {
        Some(declared) => path_inputs(declared, &paths.prefixes),
        None => Vec::new(),
    };
    for input in &inputs {
        if directories.binary_search_by(|d| d.as_str().cmp(input)).is_err() {
            let commit = data.pins.get(repository).map(String::as_str).unwrap_or("?");
            return Err(ProtocolError::new(
                ErrorCode::UnknownPath,
                format!(
                    "build input {input:?} that {repository}'s path-inputs declare for the \
                     selected prefixes names no directory of the repository at commit {commit}"
                ),
            ));
        }
    }
    Ok(PlannedPathSelection {
        repository: repository.to_string(),
        prefixes: paths.prefixes.clone(),
        isolation: PathIsolation::FocusOnly,
        inputs,
    })
}

/// Whether `path` is `directory` or lies below it (`/`-separated, no
/// trailing `/`).
fn within(path: &str, directory: &str) -> bool {
    path == directory || path.strip_prefix(directory).is_some_and(|rest| rest.starts_with('/'))
}

/// The build inputs of `prefixes` by the membership's `path-inputs`: the
/// inputs of every declared directory that holds a selected path or lies
/// below one, transitively over the inputs it adds, without the paths a
/// prefix (or another input) already covers. Sorted and unique.
fn path_inputs(declared: &BTreeMap<String, Vec<String>>, prefixes: &[String]) -> Vec<String> {
    let trim = |path: &str| path.strip_suffix('/').unwrap_or(path).to_string();
    let selected: Vec<String> = prefixes.iter().map(|prefix| trim(prefix)).collect();
    let mut covered: BTreeSet<String> = selected.iter().cloned().collect();
    let mut queue: VecDeque<String> = selected.into_iter().collect();
    while let Some(path) = queue.pop_front() {
        for (directory, inputs) in declared {
            let directory = trim(directory);
            if !(within(&path, &directory) || within(&directory, &path)) {
                continue;
            }
            for input in inputs {
                let input = trim(input);
                if covered.insert(input.clone()) {
                    queue.push_back(input);
                }
            }
        }
    }
    let prefixes: BTreeSet<String> = prefixes.iter().map(|prefix| trim(prefix)).collect();
    // An input below another selected or input directory is held with it.
    covered
        .iter()
        .filter(|path| !prefixes.contains(*path))
        .filter(|path| !covered.iter().any(|other| other != *path && within(path, other)))
        .cloned()
        .collect()
}

#[cfg(test)]
mod tests {
    //! # Mocks
    //!
    //! None: `plan_from` is a pure function of the snapshot's data, which is
    //! written here as `resolve` would record it.

    use super::*;

    fn data(path_inputs: &str) -> SnapshotData {
        let text = format!(
            "[repositories.mono]\npath = \"mono\"\nurl = \"u\"\n\
             [repositories.mono.path-inputs]\n{path_inputs}\n\
             [projects.all]\nrepositories = [\"mono\"]\n"
        );
        SnapshotData {
            membership_path: DEFAULT_MEMBERSHIP_PATH.to_string(),
            membership: Membership::parse(&text).expect("membership"),
            pins: BTreeMap::from([("mono".to_string(), "a".repeat(40))]),
            track: BTreeMap::new(),
            directories: BTreeMap::from([(
                "mono".to_string(),
                [
                    "libs",
                    "libs/core",
                    "libs/util",
                    "packages",
                    "packages/alpha",
                    "packages/alpha/src",
                    "packages/beta",
                    "tools",
                ]
                .iter()
                .map(|d| d.to_string())
                .collect(),
            )]),
        }
    }

    fn plan_paths(data: &SnapshotData, prefixes: &[&str]) -> Result<Plan, ProtocolError> {
        plan_from(
            data,
            "sha256:x",
            &["all".to_string()],
            Some(&["mono".to_string()]),
            Some(&PathSelection {
                repository: "mono".to_string(),
                prefixes: prefixes.iter().map(|p| p.to_string()).collect(),
            }),
        )
    }

    /// NSP6: a path selection's plan reports the declared build inputs of
    /// its prefixes, transitively, for a declared directory holding a prefix
    /// or lying below one, without what a prefix already covers.
    #[test]
    fn path_selection_reports_declared_build_inputs() {
        let data = data(
            "\"packages/alpha\" = [\"libs/core\"]\n\"libs/core\" = [\"libs/util\"]\n\
             \"packages/beta\" = [\"tools\"]\n",
        );
        let inputs = |prefixes: &[&str]| {
            plan_paths(&data, prefixes)
                .expect("plan")
                .path_selection
                .expect("selection")
                .inputs
        };
        assert_eq!(inputs(&["packages/alpha"]), ["libs/core", "libs/util"]);
        // A prefix below a declared directory needs what it needs.
        assert_eq!(inputs(&["packages/alpha/src"]), ["libs/core", "libs/util"]);
        // A prefix above declared directories needs what each needs.
        assert_eq!(inputs(&["packages"]), ["libs/core", "libs/util", "tools"]);
        // What a prefix covers is not an input.
        assert_eq!(inputs(&["packages/alpha", "libs"]), Vec::<String>::new());
        assert_eq!(inputs(&["packages/beta"]), ["tools"]);
        assert_eq!(inputs(&["tools"]), Vec::<String>::new());
    }

    /// NSP6: a declared input the repository lacks at the pinned commit is
    /// refused with `unknown-path`, naming it.
    #[test]
    fn a_missing_build_input_is_unknown_path() {
        let data = data("\"packages/alpha\" = [\"libs/gone\"]\n");
        let error = plan_paths(&data, &["packages/alpha"]).expect_err("refused");
        assert_eq!(error.code, ErrorCode::UnknownPath, "{error:?}");
        assert!(error.message.contains("libs/gone"), "{error:?}");
        // The negative control: a prefix that needs nothing plans.
        assert!(plan_paths(&data, &["packages/beta"]).is_ok());
    }
}
