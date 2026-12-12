// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The Reprobuild project materializer: Reprobuild's projects, repo-sets,
//! repo fragments and lock records, mapped onto the project materializer
//! protocol (`specs/Workspace-Repositories.md` §"Project materializer
//! protocol", "Reprobuild adapter").
//!
//! The workspace source is the workspace's **metadata repository**
//! (`projects/`, `repo-sets/`, `repos/`, `url-prefixes/`, …). The adapter has
//! no parser for it: every fact comes from a `repro` command ([`repro`]).
//!
//! - `describe` reports the protocol version, platforms, capabilities and the
//!   configuration schema (`repro`, `pins`).
//! - `resolve` fetches the metadata revision into a bare repository of the
//!   preparer-owned cache, asks `repro` which projects it defines and, for
//!   each, which repositories it holds (`ws projects resolve --at=<commit>`),
//!   then pins every repository: to the commit a lock source gives it (`ws
//!   restore`, for a project the configuration's `pins` names) or to the tip
//!   of the branch or pin its fragment declares. The snapshot records the
//!   closure of every project, each repository's place and URL, its pin, and
//!   its `track`. Nothing outside the cache is written: not the user's
//!   `.repro/`, not the host-wide clones cache.
//! - `plan` is a pure function of the snapshot: the closure of the selected
//!   projects (or repository subset), with the reason for each repository.
//! - `materialize` clones each planned repository at its pinned commit, as
//!   the plain Git adapter does (the pins are already Reprobuild's answer).
//!
//! **Tracked branches.** A repository's `track` is the one branch its repo
//! fragment declares (`branch` in the resolve report: the fragment's
//! mainline, directly or through its profile), and empty when the report
//! carries none, for the workspace event feed
//! (`specs/Workspace-Repositories.md` §"Tracked branches").
//!
//! **Closure.** A repo fragment declares identity and placement, never
//! dependencies (`reprobuild-pm/spec/Workspace-Manifests.md` §"`repos/<repo>.toml`"),
//! so the closure of a selection is its projects' members and no repository
//! depends on another.
//!
//! **URLs with credentials.** A fragment's fetch URL, the workspace source and
//! a pin's record store may embed a credential (`https://user:token@host/…`),
//! and the errors quote them, as do `repro`'s and Git's diagnostics. No error
//! the adapter returns carries it: every one passes through
//! [`ah_project_materializer::redact::redact_userinfo`] (SEC-664), given the
//! URLs of the configuration and the parameters (a plan's included) and the
//! fetch URLs the projects declared before it failed.

pub mod repro;

use ah_git_materializer::git;
use ah_project_materializer::adapter::ProjectMaterializerAdapter;
use ah_project_materializer::canonical::snapshot_id;
use ah_project_materializer::capability;
use ah_project_materializer::protocol::{
    CatalogProject, ClosureReason, DescribeParams, DescribeResult, ErrorCode, MaterializeParams,
    MaterializeResult, Plan, PlanParams, PlannedRepository, ProtocolError, ResolutionSnapshot,
    ResolveParams, ResolveResult, ResolvedSource, SUPPORTED_PROTOCOL_VERSIONS,
};
use ah_project_materializer::redact::{redact_userinfo, url_strings};
use ah_project_materializer::track::check_tracked_branch;
use repro::{PinSource, ReportedRepository, Repro};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

/// The name `describe` reports, the snapshot's `materializer` and the id a
/// workspace names to be planned through this adapter.
pub const NAME: &str = "reprobuild";

/// The adapter's configuration.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct ReprobuildConfig {
    /// The `repro` program: an absolute path, or a bare name looked up on
    /// `PATH` (the default, `repro`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repro: Option<String>,
    /// Projects whose repositories are pinned by a lock source instead of the
    /// tip of their declared branch, by project name.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub pins: BTreeMap<String, PinSource>,
}

/// The JSON Schema of [`ReprobuildConfig`], as `describe` publishes it.
pub fn config_schema() -> Value {
    json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "type": "object",
        "properties": {
            "repro": {
                "description": "The repro program: an absolute path, or a bare name looked up on PATH.",
                "type": "string",
                "minLength": 1
            },
            "pins": {
                "description": "Per project, where its pins come from instead of the tip of each repository's declared branch: a snapshot of the metadata revision, or a lock record.",
                "type": "object",
                "additionalProperties": {
                    "type": "object",
                    "properties": {
                        "snapshot": { "type": "string", "minLength": 1 },
                        "record": { "type": "string", "minLength": 1 },
                        "record-store": { "type": "string", "minLength": 1 },
                        "record-store-at": { "type": "string", "minLength": 1 }
                    },
                    "additionalProperties": false
                }
            }
        },
        "additionalProperties": false
    })
}

/// A repository of the snapshot.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RepositoryData {
    /// Where it is placed, relative to the workspace root.
    pub path: String,
    /// What it is fetched from.
    pub url: String,
    /// What its fragment says it sits on: a pin, else its branch.
    pub revision: String,
    /// The commit it is pinned to.
    pub commit: String,
    /// The branches the workspace event feed follows: the one its fragment
    /// declares, or none.
    pub track: Vec<String>,
}

/// What `resolve` pins, as the snapshot's `data`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SnapshotData {
    /// Every project the metadata revision defines, with the repositories of
    /// its closure (names of [`SnapshotData::repositories`]) in Reprobuild's
    /// union order.
    pub projects: BTreeMap<String, Vec<String>>,
    /// Every repository some project reaches, by fragment name.
    pub repositories: BTreeMap<String, RepositoryData>,
}

/// The Reprobuild adapter.
#[derive(Clone, Debug, Default)]
pub struct ReprobuildMaterializer;

fn config_of(config: &Value) -> Result<ReprobuildConfig, ProtocolError> {
    let parsed: ReprobuildConfig = serde_json::from_value(config.clone())
        .map_err(|e| ProtocolError::new(ErrorCode::InvalidConfiguration, e.to_string()))?;
    for (project, source) in &parsed.pins {
        source.validate().map_err(|e| {
            ProtocolError::new(
                ErrorCode::InvalidConfiguration,
                format!("pins of {project}: {e}"),
            )
        })?;
    }
    Ok(parsed)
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

/// The branches a repository tracks: the one its fragment declares. A
/// declared branch the feed could not follow is a refusal of the metadata,
/// as an invalid `track` entry is in the plain Git membership.
pub fn track_of(repository: &ReportedRepository) -> Result<Vec<String>, String> {
    if repository.branch.is_empty() {
        return Ok(Vec::new());
    }
    check_tracked_branch(&repository.branch).map_err(|e| {
        format!(
            "repository {} declares the branch {:?}, which cannot be tracked: {e}",
            repository.name, repository.branch
        )
    })?;
    Ok(vec![repository.branch.clone()])
}

/// A directory of the cache that is removed when it goes out of scope. It is
/// always a fresh child of the cache the adapter owns.
struct Scratch(PathBuf);

impl Scratch {
    fn new(cache: &Path, kind: &str) -> Result<Self, String> {
        let parent = cache.join(kind);
        std::fs::create_dir_all(&parent)
            .map_err(|e| format!("cannot create {}: {e}", parent.display()))?;
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        Ok(Self(parent.join(format!("{}-{nanos}", std::process::id()))))
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A checkout of the metadata at `commit` under the cache, for the commands
/// that need a working tree (listing the projects; restoring). Content
/// addressed, so a repeat `resolve` reuses it; made beside its place and
/// renamed, so a killed `resolve` leaves no half-made checkout.
fn metadata_checkout(cache: &Path, bare: &Path, commit: &str) -> Result<PathBuf, String> {
    let target = cache.join("metadata").join(commit);
    if target.join(".git").exists() {
        return Ok(target);
    }
    let staging = Scratch::new(cache, "metadata-staging")?;
    std::fs::create_dir_all(&staging.0)
        .map_err(|e| format!("cannot create {}: {e}", staging.0.display()))?;
    git::git(&staging.0, &["init", "--quiet"])?;
    let pin = format!("refs/ah/pins/{commit}");
    git::git(
        &staging.0,
        &[
            "fetch",
            "--quiet",
            "--no-tags",
            "--",
            &bare.display().to_string(),
            &pin,
        ],
    )?;
    git::git(
        &staging.0,
        &[
            "-c",
            "advice.detachedHead=false",
            "checkout",
            "--quiet",
            "--detach",
            "FETCH_HEAD",
        ],
    )?;
    let parent = target.parent().ok_or("the checkout has no parent")?;
    std::fs::create_dir_all(parent)
        .map_err(|e| format!("cannot create {}: {e}", parent.display()))?;
    match std::fs::rename(&staging.0, &target) {
        Ok(()) => Ok(target),
        // A concurrent `resolve` of the same commit published first.
        Err(_) if target.join(".git").exists() => Ok(target),
        Err(e) => Err(format!("cannot publish {}: {e}", target.display())),
    }
}

/// The commits of `repositories`, restored from `source` into a scratch
/// directory of the cache: what `repro ws restore` checked out and verified
/// against the lock source.
fn restored_pins(
    repro: &Repro,
    cache: &Path,
    checkout: &Path,
    commit: &str,
    project: &str,
    source: &PinSource,
    repositories: &[ReportedRepository],
) -> Result<BTreeMap<String, String>, String> {
    let scratch = Scratch::new(cache, "restores")?;
    repro.restore(checkout, commit, project, source, &scratch.0)?;
    let mut pins = BTreeMap::new();
    for repository in repositories {
        let place = scratch.0.join(repro::relative_path(&repository.path)?);
        let head = git::git(&place, &["rev-parse", "--verify", "HEAD^{commit}"])
            .map_err(|e| format!("restored repository {}: {e}", repository.name))?;
        pins.insert(repository.name.clone(), head);
    }
    Ok(pins)
}

/// Whether two reports of one fragment (from two projects) agree on
/// everything that decides placement and content.
fn same_declaration(a: &ReportedRepository, b: &ReportedRepository) -> bool {
    a.path == b.path
        && a.fetch_url == b.fetch_url
        && a.revision == b.revision
        && a.branch == b.branch
}

/// Every protocol error of the adapter leaves through here. What an error
/// quotes may be a repository URL (a fragment's fetch URL, as the refusal of
/// two projects that declare one repository differently names both), the
/// workspace source, or a URL that `repro` or Git repeats, cut at a space in
/// its password or without its scheme (ssh's `user:token@host: Permission
/// denied`): none reaches the preparer with its user information (SEC-664).
impl ProjectMaterializerAdapter for ReprobuildMaterializer {
    fn describe(
        &self,
        config: &Value,
        params: DescribeParams,
    ) -> Result<DescribeResult, ProtocolError> {
        let given = given_urls(config, &params);
        self.describe_unredacted(config, params).map_err(|e| redacted(e, &given))
    }

    fn resolve(
        &self,
        config: &Value,
        params: ResolveParams,
    ) -> Result<ResolveResult, ProtocolError> {
        let mut given = given_urls(config, &params);
        self.resolve_unredacted(config, params, &mut given)
            .map_err(|e| redacted(e, &given))
    }

    fn plan(&self, config: &Value, params: PlanParams) -> Result<Plan, ProtocolError> {
        let given = given_urls(config, &params);
        self.plan_unredacted(config, params).map_err(|e| redacted(e, &given))
    }

    fn materialize(
        &self,
        config: &Value,
        params: MaterializeParams,
    ) -> Result<MaterializeResult, ProtocolError> {
        let given = given_urls(config, &params);
        self.materialize_unredacted(config, params).map_err(|e| redacted(e, &given))
    }
}

/// The URLs an operation is given, which its error may quote: those of its
/// configuration (a pin's record store) and of its parameters (the workspace
/// source, the repositories of a snapshot or a plan).
fn given_urls(config: &Value, params: &impl Serialize) -> Vec<String> {
    // The parameter types are plain data, so this fails for none of them.
    let params = serde_json::to_value(params).unwrap_or(Value::Null);
    [config, &params]
        .into_iter()
        .flat_map(url_strings)
        .map(str::to_string)
        .collect()
}

/// `error` with the user information of every URL its message quotes, and of
/// every URL of `given` wherever the message repeats it, removed
/// ([`redact_userinfo`]).
fn redacted(mut error: ProtocolError, given: &[String]) -> ProtocolError {
    let given: Vec<&str> = given.iter().map(String::as_str).collect();
    error.message = redact_userinfo(&error.message, &given);
    error
}

impl ReprobuildMaterializer {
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
            // Fragments declare no credential references, so only the fetch.
            capabilities: vec![capability::NETWORK_FETCH.to_string()],
            config_schema: config_schema(),
            // Schema version 1: no path-prefix selections
            // (`specs/Workspace-Repositories.md` § "Path-prefix selections"),
            // so the preparer never sends this materializer `paths`.
            schema_version: None,
        })
    }

    /// `resolve`, its error not yet redacted. `declared_urls` gathers the
    /// fetch URLs the projects declare as `repro` reports them, so that an
    /// error that repeats one later loses its user information too.
    fn resolve_unredacted(
        &self,
        config: &Value,
        params: ResolveParams,
        declared_urls: &mut Vec<String>,
    ) -> Result<ResolveResult, ProtocolError> {
        let config = config_of(config)?;
        let cache = PathBuf::from(&params.cache_dir);
        if !cache.is_absolute() {
            return Err(ProtocolError::new(
                ErrorCode::InvalidRequest,
                "cache_dir must be absolute",
            ));
        }
        let failed = |e: String| ProtocolError::new(ErrorCode::ResolveFailed, e);
        let invalid = |e: String| ProtocolError::new(ErrorCode::InvalidMembership, e);
        let repro = Repro::new(
            config.repro.as_deref().unwrap_or("repro"),
            &cache.join("repro-clone-pool"),
        )
        .map_err(|e| ProtocolError::new(ErrorCode::InvalidConfiguration, e))?;

        let bare = ah_git_materializer::cache_repo(&cache, "sources", &params.source.repository);
        let commit = git::fetch_pin(&bare, &params.source.repository, &params.source.revision)
            .map_err(failed)?;
        let checkout = metadata_checkout(&cache, &bare, &commit).map_err(failed)?;
        let names = repro.catalog(&checkout).map_err(failed)?;
        if let Some(unknown) = config.pins.keys().find(|p| !names.contains(p)) {
            return Err(ProtocolError::new(
                ErrorCode::InvalidConfiguration,
                format!("pins name the project {unknown}, which the metadata does not define"),
            ));
        }

        // The closure of every project, as Reprobuild resolves it.
        let mut projects = BTreeMap::new();
        let mut declared: BTreeMap<String, ReportedRepository> = BTreeMap::new();
        let mut pinned: BTreeMap<String, String> = BTreeMap::new();
        for name in &names {
            let repositories = repro.resolve_set(&bare, &commit, name).map_err(invalid)?;
            declared_urls.extend(repositories.iter().map(|r| r.fetch_url.clone()));
            let mut members = Vec::new();
            for repository in &repositories {
                match declared.get(&repository.name) {
                    Some(seen) if !same_declaration(seen, repository) => {
                        return Err(invalid(format!(
                            "projects declare the repository {} differently ({} at {} against {} at {})",
                            repository.name,
                            seen.fetch_url,
                            seen.path,
                            repository.fetch_url,
                            repository.path
                        )));
                    }
                    Some(_) => {}
                    None => {
                        declared.insert(repository.name.clone(), repository.clone());
                    }
                }
                members.push(repository.name.clone());
            }
            if let Some(source) = config.pins.get(name) {
                let commits = restored_pins(
                    &repro,
                    &cache,
                    &checkout,
                    &commit,
                    name,
                    source,
                    &repositories,
                )
                .map_err(failed)?;
                for (repository, pin) in commits {
                    match pinned.get(&repository) {
                        Some(other) if *other != pin => {
                            return Err(failed(format!(
                                "the pins of the projects disagree about {repository}: {other} and {pin}"
                            )));
                        }
                        _ => {
                            pinned.insert(repository, pin);
                        }
                    }
                }
            }
            projects.insert(name.clone(), members);
        }

        // Every repository reached by some project is pinned: by its lock
        // source when a project's pins named it, else to the tip of its
        // declared branch (or the pin the fragment declares).
        let mut repositories = BTreeMap::new();
        for (name, repository) in &declared {
            let bare =
                ah_git_materializer::cache_repo(&cache, "repositories", &repository.fetch_url);
            let wanted = pinned.get(name).unwrap_or(&repository.revision);
            let pin = git::fetch_pin(&bare, &repository.fetch_url, wanted)
                .map_err(|e| failed(format!("repository {name}: {e}")))?;
            repositories.insert(
                name.clone(),
                RepositoryData {
                    path: repository.path.clone(),
                    url: repository.fetch_url.clone(),
                    revision: repository.revision.clone(),
                    commit: pin,
                    track: track_of(repository).map_err(invalid)?,
                },
            );
        }

        let data = SnapshotData {
            projects,
            repositories,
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
        if params.paths.is_some() {
            // A schema-version-1 materializer: a path selection is refused,
            // never ignored, so a caller that skipped the preparer's version
            // check cannot get a plan that does not answer its request.
            return Err(ProtocolError::new(
                ErrorCode::InvalidRequest,
                "path-prefix selections need schema version 2; this materializer reports 1",
            ));
        }
        let data = data_of(&params.snapshot)?;
        plan_from(
            &data,
            &params.snapshot.id,
            &params.projects,
            params.repositories.as_deref(),
        )
    }

    fn materialize_unredacted(
        &self,
        _config: &Value,
        params: MaterializeParams,
    ) -> Result<MaterializeResult, ProtocolError> {
        // The pins are fixed in the plan, which the preparer has authorized:
        // materializing them is the plain Git adapter's clone at a pinned
        // commit, and uses none of its configuration.
        ah_git_materializer::GitMaterializer.materialize(&json!({}), params)
    }
}

/// The plan of `projects` (narrowed to `subset`) over a snapshot's data: a
/// pure function.
pub fn plan_from(
    data: &SnapshotData,
    snapshot_id: &str,
    projects: &[String],
    subset: Option<&[String]>,
) -> Result<Plan, ProtocolError> {
    for project in projects {
        if !data.projects.contains_key(project) {
            return Err(ProtocolError::new(
                ErrorCode::UnknownProject,
                format!(
                    "project {project} is not defined (defined: {:?})",
                    data.projects.keys().collect::<Vec<_>>()
                ),
            ));
        }
    }
    let members: BTreeSet<&str> = projects
        .iter()
        .flat_map(|project| data.projects[project].iter().map(String::as_str))
        .collect();

    let mut reasons: BTreeMap<String, BTreeSet<ClosureReason>> = BTreeMap::new();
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
            }
        }
        None => {
            for project in projects {
                for id in &data.projects[project] {
                    reasons.entry(id.clone()).or_default().insert(ClosureReason::Project {
                        project: project.clone(),
                    });
                }
            }
        }
    }

    let mut repositories = Vec::new();
    for (id, why) in reasons {
        let repository = data.repositories.get(&id).ok_or_else(|| {
            ProtocolError::new(
                ErrorCode::InvalidRequest,
                format!("the snapshot records no repository {id}"),
            )
        })?;
        repositories.push(PlannedRepository {
            id,
            path: repository.path.clone(),
            url: repository.url.clone(),
            git_ref: Some(repository.revision.clone()),
            commit: repository.commit.clone(),
            depends_on: Vec::new(),
            reasons: why.into_iter().collect(),
            credential: None,
            track: repository.track.clone(),
        });
    }
    Ok(Plan {
        snapshot_id: snapshot_id.to_string(),
        projects: projects.to_vec(),
        catalog: data
            .projects
            .iter()
            .map(|(name, members)| CatalogProject {
                name: name.clone(),
                description: None,
                repositories: members.clone(),
            })
            .collect(),
        repositories,
        build_inputs: Vec::new(),
        required_credentials: Vec::new(),
        required_capabilities: vec![capability::NETWORK_FETCH.to_string()],
        path_selection: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reported(branch: &str) -> ReportedRepository {
        ReportedRepository {
            name: "lib".into(),
            path: "lib".into(),
            fetch_url: "file:///x/lib".into(),
            revision: "main".into(),
            branch: branch.into(),
            vcs: "git".into(),
        }
    }

    #[test]
    fn track_is_the_declared_branch_or_nothing() {
        assert_eq!(
            track_of(&reported("release/1.x")).expect("track"),
            ["release/1.x"]
        );
        assert!(track_of(&reported("")).expect("track").is_empty());
        for bad in ["refs/heads/x", "a*b", "-x", "a..b"] {
            assert!(track_of(&reported(bad)).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn the_configuration_is_strict() {
        assert!(config_of(&json!({})).is_ok());
        assert!(
            config_of(&json!({"repro": "/bin/repro", "pins": {"web": {"snapshot": "s"}}})).is_ok()
        );
        for bad in [
            json!({"unknown": 1}),
            json!({"pins": {"web": {}}}),
            json!({"pins": {"web": {"snapshot": "s", "record": "p/r@a"}}}),
            json!({"pins": {"web": {"snapshot": "s", "extra": 1}}}),
        ] {
            assert_eq!(
                config_of(&bad).unwrap_err().code,
                ErrorCode::InvalidConfiguration,
                "{bad}"
            );
        }
    }

    #[test]
    fn two_declarations_of_one_fragment_must_agree() {
        let a = reported("main");
        let mut b = a.clone();
        assert!(same_declaration(&a, &b));
        b.fetch_url = "file:///y/lib".into();
        assert!(!same_declaration(&a, &b));
    }

    fn data() -> SnapshotData {
        let repository = |path: &str, branch: &str| RepositoryData {
            path: path.to_string(),
            url: format!("file:///r/{path}"),
            revision: "main".to_string(),
            commit: "a".repeat(40),
            track: branch.is_empty().then(Vec::new).unwrap_or_else(|| vec![branch.to_string()]),
        };
        SnapshotData {
            projects: [("web", vec!["lib", "app"]), ("cli", vec!["lib", "tool"])]
                .into_iter()
                .map(|(p, m)| (p.to_string(), m.into_iter().map(str::to_string).collect()))
                .collect(),
            repositories: [
                ("lib", repository("lib", "main")),
                ("app", repository("app", "dev")),
                ("tool", repository("tool", "")),
            ]
            .into_iter()
            .map(|(n, r)| (n.to_string(), r))
            .collect(),
        }
    }

    #[test]
    fn a_shared_repository_is_in_the_closure_once_with_every_reason() {
        let plan = plan_from(&data(), "snap", &["web".into(), "cli".into()], None).expect("plan");
        let ids: Vec<&str> = plan.repositories.iter().map(|r| r.id.as_str()).collect();
        assert_eq!(ids, ["app", "lib", "tool"]);
        let lib = plan.repository("lib").expect("lib");
        assert_eq!(lib.reasons.len(), 2, "{:?}", lib.reasons);
        assert_eq!(lib.track, ["main"]);
        assert!(plan.repository("tool").expect("tool").track.is_empty());
        assert!(plan.repositories.iter().all(|r| r.depends_on.is_empty()));
        assert_eq!(plan.catalog.len(), 2);
    }

    #[test]
    fn the_empty_selection_answers_the_catalog_alone() {
        let plan = plan_from(&data(), "snap", &[], None).expect("plan");
        assert!(plan.repositories.is_empty());
        assert_eq!(plan.catalog.len(), 2);
    }

    #[test]
    fn unknown_projects_and_repositories_are_refused() {
        assert_eq!(
            plan_from(&data(), "snap", &["mobile".into()], None).unwrap_err().code,
            ErrorCode::UnknownProject
        );
        assert_eq!(
            plan_from(
                &data(),
                "snap",
                &["web".into()],
                Some(&["tool".to_string()])
            )
            .unwrap_err()
            .code,
            ErrorCode::UnknownRepository
        );
        let subset = plan_from(&data(), "snap", &["web".into()], Some(&["app".to_string()]))
            .expect("subset");
        assert_eq!(subset.repositories.len(), 1);
        assert_eq!(subset.repositories[0].reasons, [ClosureReason::Selected]);
    }
}
