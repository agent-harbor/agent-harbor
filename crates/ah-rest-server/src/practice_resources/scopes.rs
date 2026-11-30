// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The instantiation scopes of an organization and the Extensions effectively
//! enabled in each: the IO half of the desired set
//! (`specs/Enabled-Practices.md` § "Practice-owned server resources").
//!
//! - A **workspace scope** is every workspace of the organization's catalog
//!   whose enrollment is in force (provisional or enrolled): only an enrolled
//!   workspace may own server-side contributions
//!   (`specs/Workspace-Repositories.md` § "Identity", "Trusted enrollment").
//!   Its configuration is the server's database layers — organization, the
//!   workspace's team, the workspace — over the built-in Extensions' default
//!   enablement.
//! - A **repository scope** is every catalog repository (`repos`) whose
//!   checkout this server can read and whose workspace, detected at its root
//!   as `ah workspace migrate` maps a path to an identity
//!   (`specs/Workspace-Repositories.md` § "Identity" → Migration, step 2), is
//!   one of those workspaces. Its configuration adds the repository's
//!   committed `.agents/config.toml` (at its default branch, else `HEAD`: a
//!   commit that changes the file changes the scope's configuration, an
//!   uncommitted edit does not) at the in-tree repository tier and its DB
//!   repository layer above it.
//!
//! Each scope's Extension set is resolved exactly as a session's is: the
//! shared enablement resolver with the entitlement and disabled-state clamps,
//! then the final enablement step. A scope whose set does not resolve (a
//! configuration error, a repository file that cannot be read) is reported
//! as unresolved, and reconciliation leaves what it owns untouched.

use ah_process_output::ReliableOutput as _;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use ah_domain_types::practice_owner::InstantiationScope;
use ah_extensions::EntitlementSource;
use ah_extensions::enablement::{ExtensionFacts, resolve_enablement};
use ah_extensions::owned_parts::{EffectiveExtension, ScopeInput};
use ah_extensions::store::ExtensionStore as _;
use ah_local_db::{
    CatalogWorkspace, RepoRecord, RepoStore, TeamId, TenantContext, TenantId, WorkspaceCatalog,
};
use anyhow::{Context as _, Result, anyhow};
use serde_json::Value as Json;

use crate::config::{DbLayerSelectors, assemble_db_injected_layers, merge_database_layers};
use crate::state::AppState;

/// The repository-scope configuration file, relative to a repository's root.
const REPO_CONFIG_PATH: &str = ".agents/config.toml";

/// One scope and its resolved Extension set, with what an applier needs to
/// materialize a resource there.
#[derive(Clone, Debug)]
pub struct ScopeContext {
    /// The scope and its effective Extensions.
    pub input: ScopeInput,
    /// The checkout root of a repository scope's repository.
    pub repository_root: Option<String>,
}

/// One candidate scope before its configuration is resolved.
struct Candidate {
    scope: InstantiationScope,
    team_id: Option<String>,
    repository: Option<RepoRecord>,
}

/// The scopes of organization `org_id` with their resolved Extension sets.
/// `only` restricts the work to one scope (the fire-time check); the result
/// is then that scope, or nothing when it no longer exists.
pub async fn org_scopes(
    state: &AppState,
    org_id: &str,
    entitlement: &Arc<dyn EntitlementSource + Send + Sync>,
    only: Option<&InstantiationScope>,
) -> Result<Vec<ScopeContext>> {
    let tenant = TenantContext::new(
        TenantId::new(org_id).map_err(|error| anyhow!("organization {org_id:?}: {error}"))?,
    );
    let workspaces: Vec<CatalogWorkspace> = {
        let mut tx = state.db.begin_tenant_tx(org_id).await?;
        let rows = WorkspaceCatalog::list_active_in_org(tx.as_mut(), org_id).await?;
        tx.commit().await?;
        rows.into_iter()
            .filter(|workspace| only.is_none_or(|scope| scope.workspace_id() == workspace.uid))
            .collect()
    };
    let mut candidates = Vec::new();
    let wants_workspace_scopes =
        only.is_none_or(|scope| matches!(scope, InstantiationScope::Workspace { .. }));
    if wants_workspace_scopes {
        for workspace in &workspaces {
            candidates.push(Candidate {
                scope: InstantiationScope::Workspace {
                    workspace_id: workspace.uid.clone(),
                },
                team_id: workspace.team_id.clone(),
                repository: None,
            });
        }
    }
    if only.is_none_or(|scope| matches!(scope, InstantiationScope::Repository { .. })) {
        candidates.extend(repository_candidates(state, &tenant, &workspaces, only).await?);
    }

    // The installed Extensions with the built-ins of the server's ah-lib
    // beneath them, as every server consumer resolves them.
    let store = Arc::new(
        tokio::task::spawn_blocking(|| {
            ah_extensions::builtin::InstalledWithBuiltins::with_default_ah_lib(
                ah_extensions::store::extensions_store_roots(),
            )
        })
        .await
        .context("loading the Extension store panicked")?,
    );
    let mut scopes = Vec::with_capacity(candidates.len());
    for candidate in candidates {
        let extensions = resolve_scope(state, org_id, &candidate, &store, entitlement)
            .await
            .map_err(|error| format!("{error:#}"));
        scopes.push(ScopeContext {
            input: ScopeInput {
                scope: candidate.scope,
                extensions,
            },
            repository_root: candidate.repository.and_then(|repo| repo.root_path),
        });
    }
    Ok(scopes)
}

/// The repository scopes among the organization's catalog repositories: those
/// whose detected workspace is one of `workspaces`.
async fn repository_candidates(
    state: &AppState,
    tenant: &TenantContext,
    workspaces: &[CatalogWorkspace],
    only: Option<&InstantiationScope>,
) -> Result<Vec<Candidate>> {
    // A repository row belongs to a team or to the organization. The rows of
    // the teams owning the active workspaces, and the organization-level
    // rows, are the ones a workspace's repository can be.
    let teams: BTreeSet<Option<String>> = workspaces.iter().map(|w| w.team_id.clone()).collect();
    let mut repositories: BTreeMap<i64, RepoRecord> = BTreeMap::new();
    for team in teams {
        let team = team
            .map(TeamId::new)
            .transpose()
            .map_err(|error| anyhow!("a workspace's team: {error}"))?;
        let store = RepoStore::for_database(state.db.as_ref(), tenant)
            .with_team(team)
            .with_org_level_access(true);
        for repo in store.list().await? {
            repositories.insert(repo.id, repo);
        }
    }
    if let Some(wanted) = only.and_then(InstantiationScope::repository_id) {
        repositories.retain(|id, _| *id == wanted);
    }
    let by_uid: BTreeMap<&str, &CatalogWorkspace> =
        workspaces.iter().map(|w| (w.uid.as_str(), w)).collect();
    let roots: Vec<(i64, PathBuf)> = repositories
        .values()
        .filter_map(|repo| repo.root_path.as_ref().map(|root| (repo.id, PathBuf::from(root))))
        .collect();
    // Detection reads the filesystem.
    let detected = tokio::task::spawn_blocking(move || {
        roots
            .into_iter()
            .filter_map(|(id, root)| {
                let workspace = ah_core::workspace::detect_workspace(&root)?;
                (workspace.id_kind == ah_core::workspace::WorkspaceIdKind::Enrolled)
                    .then_some((id, workspace.id))
            })
            .collect::<Vec<_>>()
    })
    .await
    .context("repository workspace detection panicked")?;
    let mut candidates = Vec::new();
    for (repository_id, workspace_uid) in detected {
        let Some(workspace) = by_uid.get(workspace_uid.as_str()) else {
            continue;
        };
        if only.is_some_and(|scope| scope.workspace_id() != workspace.uid) {
            continue;
        }
        candidates.push(Candidate {
            scope: InstantiationScope::Repository {
                workspace_id: workspace.uid.clone(),
                repository_id,
            },
            team_id: workspace.team_id.clone(),
            repository: repositories.remove(&repository_id),
        });
    }
    Ok(candidates)
}

/// The Extensions effectively enabled in `candidate`'s scope, each with its
/// resolved options.
///
/// Only the database reads and the repository read wait here; the rest —
/// merging the layers, loading manifests, the entitlement decisions (which
/// may be blocking HTTP requests) and the final enablement step — is
/// synchronous and deep, and runs on the blocking pool, as filesystem and
/// blocking work should, and off whatever thread polls the reconciler.
async fn resolve_scope(
    state: &AppState,
    org_id: &str,
    candidate: &Candidate,
    store: &Arc<ah_extensions::builtin::InstalledWithBuiltins>,
    entitlement: &Arc<dyn EntitlementSource + Send + Sync>,
) -> Result<Vec<EffectiveExtension>> {
    let repo_key = candidate.repository.as_ref().map(|repo| repo.id.to_string());
    let selectors = DbLayerSelectors {
        org_id,
        team_key: candidate.team_id.as_deref(),
        workspace_key: Some(candidate.scope.workspace_id()),
        repo_key: repo_key.as_deref(),
    };
    let db_layers = assemble_db_injected_layers(&state.db, &selectors)
        .await
        .map_err(|e| anyhow!("failed to assemble database config layers: {e}"))?;
    let repo_file = match &candidate.repository {
        Some(repo) => committed_repository_file(repo).await?,
        None => None,
    };
    let store = Arc::clone(store);
    let entitlement = Arc::clone(entitlement);
    let org = org_id.to_string();
    let scope = candidate.scope.clone();
    tokio::task::spawn_blocking(move || {
        resolve_scope_blocking(
            &org,
            &scope,
            db_layers,
            repo_file,
            &store,
            entitlement.as_ref(),
        )
    })
    .await
    .context("resolving a practice scope panicked")?
}

/// The synchronous half of [`resolve_scope`].
fn resolve_scope_blocking(
    org_id: &str,
    scope: &InstantiationScope,
    mut layers: Vec<config_core::InjectedLayer>,
    repo_file: Option<(i64, String)>,
    store: &ah_extensions::builtin::InstalledWithBuiltins,
    entitlement: &(dyn EntitlementSource + Send + Sync),
) -> Result<Vec<EffectiveExtension>> {
    layers.extend(store.default_enablement_layer());
    if let Some((repository_id, content)) = repo_file {
        let layer = config_core::loader::parse_layer(&content, config_core::Scope::Repo).map_err(
            |faults| {
                anyhow!(
                    "repository {repository_id}'s committed {REPO_CONFIG_PATH} is not a valid \
                     configuration layer: {}",
                    config_core::LayerFault::join(&faults)
                )
            },
        )?;
        layers.push(config_core::InjectedLayer::new(
            config_core::Scope::Repo,
            layer.json,
        ));
    }
    let resolved = merge_database_layers(&layers)?;
    let merged = resolved.json;

    let facts = |name: &str| ExtensionFacts::from_store(store, name);
    let enablement = resolve_enablement(&merged, &[], &[], facts, entitlement, Some(org_id));
    let effective: Vec<String> = enablement
        .session_extras
        .iter()
        .chain(enablement.workspace_extras.iter())
        .cloned()
        .collect();
    let manifest_of = |name: &str| -> Option<ah_extensions::ExtensionManifest> {
        let dir = store.extension_dir(name)?;
        ah_extensions::load_extension(&dir).ok().map(|extra| extra.manifest)
    };
    ah_extensions::enablement::check_final_step(&effective, manifest_of, |name| {
        ah_extensions::enablement::describe_enablement_origin(
            name,
            &resolved.provenance,
            &[],
            &[],
            &|scope| format!("{} scope", scope.policy_tag()),
        )
    })
    .map_err(|failures| anyhow!("the Extension set of {scope} does not resolve: {failures}"))?;

    let mut extensions = Vec::new();
    for name in effective {
        let name = ah_extensions::floor::ref_identity(&name);
        let Some(manifest) = manifest_of(&name) else {
            // An enabled name with no installed manifest owns nothing.
            continue;
        };
        let overrides: BTreeMap<String, String> = merged
            .get("extensions")
            .and_then(|e| e.get(&name))
            .and_then(|n| n.get("options"))
            .and_then(Json::as_object)
            .map(|options| {
                options
                    .iter()
                    .filter_map(|(key, value)| {
                        crate::extensions_consume::json_scalar_to_string(value)
                            .map(|text| (key.clone(), text))
                    })
                    .collect()
            })
            .unwrap_or_default();
        let options = manifest.resolve_options(&overrides).map_err(|error| error.to_string());
        extensions.push(EffectiveExtension { manifest, options });
    }
    Ok(extensions)
}

/// The repository's committed `.agents/config.toml` (its id and the file's
/// text), or `None` when the commit has none. An unreadable checkout is an
/// error: the scope is then unresolved, and nothing it owns changes.
async fn committed_repository_file(repo: &RepoRecord) -> Result<Option<(i64, String)>> {
    let Some(root) = repo.root_path.clone() else {
        return Ok(None);
    };
    let revision = repo.default_branch.clone().unwrap_or_else(|| "HEAD".to_string());
    let content = tokio::task::spawn_blocking(move || committed_file(Path::new(&root), &revision))
        .await
        .context("reading the committed repository configuration panicked")??;
    Ok(content.map(|content| (repo.id, content)))
}

/// `.agents/config.toml` as committed at `revision` of the Git checkout at
/// `root`; `None` when the commit has no such file.
fn committed_file(root: &Path, revision: &str) -> Result<Option<String>> {
    let git = |args: &[&str]| {
        std::process::Command::new("git")
            .arg("-C")
            .arg(root)
            .args(args)
            .reliable_output()
            .with_context(|| format!("running git in {}", root.display()))
    };
    let commit = format!("{revision}^{{commit}}");
    let verified = git(&["rev-parse", "--verify", "--quiet", &commit])?;
    if !verified.status.success() {
        return Err(anyhow!(
            "{} has no commit {revision:?} to read {REPO_CONFIG_PATH} from",
            root.display()
        ));
    }
    let listed = git(&["ls-tree", "--name-only", revision, "--", REPO_CONFIG_PATH])?;
    if !listed.status.success() {
        return Err(anyhow!(
            "listing {REPO_CONFIG_PATH} at {revision} in {}: {}",
            root.display(),
            String::from_utf8_lossy(&listed.stderr).trim()
        ));
    }
    if listed.stdout.is_empty() {
        return Ok(None);
    }
    let shown = git(&["show", &format!("{revision}:{REPO_CONFIG_PATH}")])?;
    if !shown.status.success() {
        return Err(anyhow!(
            "reading {REPO_CONFIG_PATH} at {revision} in {}: {}",
            root.display(),
            String::from_utf8_lossy(&shown.stderr).trim()
        ));
    }
    String::from_utf8(shown.stdout).map(Some).map_err(|_| {
        anyhow!(
            "{REPO_CONFIG_PATH} at {revision} in {} is not UTF-8",
            root.display()
        )
    })
}
