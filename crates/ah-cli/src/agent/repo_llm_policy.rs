// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The repository LLM policy of a CLI launch (RAR3, `RAR-AREQ3`/`RAR-AREQ4`).
//!
//! A launch in a workspace is governed by every repository visible in its
//! session view: the workspace's member repositories that are not parked in
//! `<session-root>/.ah-parked/<repo-id>` (`RemainingRepos(S)`), plus any
//! repositories already in the transcript it inherits
//! (`HistoryExposedRepos(S)`). This module reads those repositories and their
//! `[repo.llm-policy]` layers from the local configuration, the
//! `[credentials.routing]` and `[manager_agent.llm-policy]` layers, and the
//! configured accounts, and resolves them through the same
//! [`ah_execution_profiles::resolve_session_llm_policy`] the execution contract
//! uses — so `ah agent start`, `ah review`, ask-expert and
//! `ah execution-profile preview` agree on what a session may use.
//!
//! Member ids are the ids the workspace membership file
//! (`<root>/.agents/projects.toml`, `[repositories.<id>] path = ...`) gives
//! them — the ids `[repositories.<id>.llm-policy]` entries, routing rules'
//! `repo-id` and the parking directory (`.ah-parked/<repo-id>`) use, whatever
//! the member's directory is called and however deep it sits. A repository the
//! membership file does not list (or a workspace without one) is identified by
//! its directory name. The trusted layers (system, user, workspace file, DB
//! org/team/workspace, environment, command line) are the launch's own
//! resolution; each member contributes its own in-tree `.agents/config.toml` /
//! `config.user.toml` and its membership entry's `llm-policy` (both untrusted
//! here, so narrowing only: the working-tree membership file is not the
//! enrolled revision).

use ah_process_output::ReliableOutput;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use ah_config_types::policy_floor::{ConfigScopeTier, ScopeRef};
use ah_config_types::sandbox_profiles::ConfigLayerView;
use ah_credentials::config::{
    ConfiguredAccount, DisjointRepoPolicyKind, EffectiveRepoLlmPolicy, GovernedRepo,
    RepoPolicyLayer,
};
use ah_credentials::remote_policy::PortableRepoLlmPolicy;
use ah_credentials::routing::{
    manager_llm_policy_from_views, repo_policy_layers_from_views, routing_layers_from_views,
};
use ah_credentials::{AccountRegistry, CredentialsConfig};
use ah_execution_profiles::session_policy::{
    RepoLlmPolicyInputs, SessionRole, parked_repositories, parking_dir,
};
use ah_execution_profiles::{ContractError, SessionLlmPolicy, resolve_session_llm_policy};
use ah_git_materializer::membership::{DEFAULT_MEMBERSHIP_PATH, Membership, RepositoryEntry};
use anyhow::Context as _;

/// Scope tags of the layers that belong to one repository rather than to the
/// whole workspace.
const REPOSITORY_SCOPES: [&str; 3] = ["repo", "repo-user", "db-repo"];

/// Scope tags above the repository scopes (`config-core` precedence): a
/// member's own repository layers are inserted below these.
const INVOCATION_SCOPES: [&str; 3] = ["environment", "cli-config", "command-line"];

fn is_repository_scope(layer: &ConfigLayerView) -> bool {
    REPOSITORY_SCOPES.contains(&layer.scope.tag.as_str())
}

/// Whether a configuration document mentions any repository LLM policy
/// source.
fn mentions_llm_policy(document: &serde_json::Value) -> bool {
    let has =
        |path: &[&str]| path.iter().try_fold(document, |value, key| value.get(*key)).is_some();
    has(&["repo", "llm-policy"])
        || has(&["credentials", "routing"])
        || has(&["manager_agent", "llm-policy"])
        || document
            .get("repositories")
            .and_then(serde_json::Value::as_object)
            .is_some_and(|repos| repos.values().any(|repo| repo.get("llm-policy").is_some()))
}

/// Whether a member's in-tree configuration files mention `llm-policy`.
fn member_mentions_llm_policy(member: &Path) -> bool {
    ["config.toml", "config.user.toml"].iter().any(|file| {
        std::fs::read_to_string(member.join(".agents").join(file))
            .is_ok_and(|text| text.contains("llm-policy"))
    })
}

/// The in-tree repository layers of `member`, as `config-core` loads them
/// (schema-gated, pin-masked against the trusted layers below them).
fn member_repository_layers(member: &Path) -> anyhow::Result<Vec<ConfigLayerView>> {
    let paths = config_core::paths::discover_paths(Some(member));
    let resolved = config_core::load_all_with_workspace_file(
        &paths,
        None,
        &[],
        None,
        config_core::FileLayerPolicy::IgnoreInvalid,
    )
    .with_context(|| format!("loading the configuration of {}", member.display()))?;
    Ok(resolved
        .sandbox_effective_config()
        .layers()
        .iter()
        .filter(|layer| is_repository_scope(layer))
        .cloned()
        .collect())
}

/// `shared` (workspace-wide layers) with `own` (one member's repository
/// layers) inserted at the repository precedence position.
fn layers_for_member(
    shared: &[ConfigLayerView],
    own: Vec<ConfigLayerView>,
) -> Vec<ConfigLayerView> {
    let split = shared
        .iter()
        .position(|layer| INVOCATION_SCOPES.contains(&layer.scope.tag.as_str()))
        .unwrap_or(shared.len());
    let mut out = shared[..split].to_vec();
    out.extend(own);
    out.extend_from_slice(&shared[split..]);
    out
}

fn origin_url(member: &Path) -> Option<String> {
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(member)
        .args(["config", "--get", "remote.origin.url"])
        .reliable_output()
        .ok()?;
    let url = String::from_utf8_lossy(&output.stdout).trim().to_string();
    (output.status.success() && !url.is_empty()).then_some(url)
}

fn member_id(root: &Path, member: &Path) -> String {
    member
        .strip_prefix(root)
        .ok()
        .filter(|relative| !relative.as_os_str().is_empty())
        .unwrap_or(member)
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| member.display().to_string())
}

/// The scope tag of a member's `[repositories.<id>.llm-policy]` entry in the
/// workspace membership file.
const MEMBERSHIP_SCOPE: &str = "workspace-membership";

/// The workspace's membership file (`<root>/.agents/projects.toml`, the plain
/// Git adapter's default `membership-path`), when it has one.
///
/// A file that does not parse is ignored (with a warning) unless it mentions
/// `llm-policy`: then the launch fails closed rather than dropping a
/// restriction it cannot read.
fn read_membership(root: &Path) -> anyhow::Result<Option<Membership>> {
    let path = root.join(DEFAULT_MEMBERSHIP_PATH);
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(error).with_context(|| format!("reading {}", path.display()));
        }
    };
    match Membership::parse(&text) {
        Ok(membership) => Ok(Some(membership)),
        Err(error) if text.contains("llm-policy") => {
            Err(anyhow::anyhow!("{}: {error}", path.display())).context(
                "the workspace membership file declares repository LLM policy but is invalid",
            )
        }
        Err(error) => {
            tracing::warn!(
                path = %path.display(),
                %error,
                "Ignoring an invalid workspace membership file for repository LLM policy"
            );
            Ok(None)
        }
    }
}

/// One member repository of a launch's workspace.
struct Member<'a> {
    /// Its id (membership-file id, else directory name).
    id: String,
    /// Its working tree: at its path, or in the parking directory.
    path: PathBuf,
    /// Its membership-file entry, when the file lists it.
    entry: Option<&'a RepositoryEntry>,
}

fn canonical(path: &Path) -> PathBuf {
    dunce::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

/// The members of the workspace at `root`: the membership file's repositories
/// present at their `path` or parked under their id, then any other repository
/// directly under the root (by directory name), then any other parked entry.
fn workspace_members<'a>(
    root: &Path,
    membership: Option<&'a Membership>,
    parked: &BTreeSet<String>,
) -> Vec<Member<'a>> {
    let parking = parking_dir(root);
    let mut members = Vec::new();
    if let Some(membership) = membership {
        for (id, entry) in &membership.repositories {
            let at = root.join(&entry.path);
            let path = if parked.contains(id) {
                parking.join(id)
            } else if at.is_dir() {
                at
            } else {
                continue;
            };
            members.push(Member {
                id: id.clone(),
                path,
                entry: Some(entry),
            });
        }
    }
    let listed: Vec<PathBuf> = members.iter().map(|member| canonical(&member.path)).collect();
    for repo in ah_core::workspace::enumerate_repos(root) {
        if listed.contains(&canonical(&repo)) {
            continue;
        }
        members.push(Member {
            id: member_id(root, &repo),
            path: repo,
            entry: None,
        });
    }
    for id in parked {
        if members.iter().any(|member| &member.id == id) {
            continue;
        }
        members.push(Member {
            id: id.clone(),
            path: parking.join(id),
            entry: None,
        });
    }
    members
}

/// What a launch's repository policy was resolved from, for diagnostics.
#[derive(Debug, Clone)]
pub struct LaunchRepoPolicy {
    /// The session root (the workspace root) whose parking directory was read.
    pub session_root: PathBuf,
    /// The resolved session policy.
    pub session: SessionLlmPolicy,
}

impl LaunchRepoPolicy {
    /// The effective policy.
    pub fn policy(&self) -> &EffectiveRepoLlmPolicy {
        &self.session.policy
    }
}

/// The workspace facts of a launch whose working directory is `start`
/// (`specs/Credentials-Management.md`, "History exposure, in general" and
/// "What the record holds, and how it grows"): the repositories the
/// workspace includes, parked or not, and whether the session's view is a
/// subset of it. The launch records them on the session's exposure record
/// beside the exposure set, whether or not any policy layer restricts the
/// workspace, so they are read here with no regard to policy.
///
/// The repositories are the workspace's members as the policy resolution
/// identifies them ([`launch_policy_inputs`]: membership-file ids, else
/// directory names): those present in the view, those parked in
/// `<root>/.ah-parked/`, and those the membership file lists that are not
/// in the view at all (a Manager's manifest-only triage root holds the
/// manifest and no member). The view is a subset when one of them is parked
/// or absent. The workspace root is `start`'s detected workspace
/// (`ah_core::workspace::detect_workspace`); a directory holding a
/// membership file and no repository (the triage root) is its own. A launch
/// outside any workspace includes no repository and its view is whole.
///
/// Reading the workspace never fails the launch: an unreadable membership
/// file or parking directory is logged and read as absent, which the facts
/// then describe.
pub fn launch_workspace_facts(start: &Path) -> ah_domain_types::WorkspaceFacts {
    let root = match ah_core::workspace::detect_workspace(start) {
        Some(workspace) => canonical(&workspace.root),
        None if start.join(DEFAULT_MEMBERSHIP_PATH).is_file() => canonical(start),
        None => return ah_domain_types::WorkspaceFacts::default(),
    };
    let membership = read_membership(&root).unwrap_or_else(|error| {
        tracing::warn!(
            root = %root.display(),
            "The workspace facts are recorded without the membership file: {error:#}"
        );
        None
    });
    let parked = parked_repositories(&root).unwrap_or_else(|error| {
        tracing::warn!(
            root = %root.display(),
            "The workspace facts are recorded without the parking directory: {error}"
        );
        BTreeSet::new()
    });
    let members = workspace_members(&root, membership.as_ref(), &parked);
    let mut view_is_subset = members.iter().any(|member| parked.contains(&member.id));
    let mut repositories: Vec<String> = Vec::with_capacity(members.len());
    for member in &members {
        if !repositories.contains(&member.id) {
            repositories.push(member.id.clone());
        }
    }
    for id in membership.iter().flat_map(|membership| membership.repositories.keys()) {
        if !repositories.contains(id) {
            repositories.push(id.clone());
            view_is_subset = true;
        }
    }
    ah_domain_types::WorkspaceFacts {
        repositories,
        view_is_subset,
    }
}

/// The repository LLM policy inputs of a launch whose working directory is
/// `start`, or `None` when no policy applies: `start` is in no workspace, or
/// nothing in its configuration or its members' configuration mentions a
/// repository LLM policy (so every account is permitted, as before RAR3).
pub async fn launch_policy_inputs(
    start: &Path,
    credentials_config: &CredentialsConfig,
    history_exposed: Vec<String>,
    role: SessionRole,
) -> anyhow::Result<Option<(PathBuf, RepoLlmPolicyInputs)>> {
    let Some(workspace) = ah_core::workspace::detect_workspace(start) else {
        return Ok(None);
    };
    // In the ordinary spelling, as every path this module compares
    // ([`canonical`]): `detect_workspace` canonicalizes with
    // `std::fs::canonicalize`, which spells a Windows root `\\?\C:\…`, and
    // the root is reported as the session's (`LaunchRepoPolicy::session_root`).
    let root = canonical(&workspace.root);
    let config_root = config_core::paths::discover_repo_root(start).unwrap_or(start.to_path_buf());
    let config = crate::config::load_config(Some(&config_root.to_string_lossy()), None, None)
        .context("loading the configuration that carries repository LLM policy")?;
    let base: Vec<ConfigLayerView> = config.effective.layers().to_vec();

    let membership = read_membership(&root)?;
    let parked = parked_repositories(&root)
        .with_context(|| format!("reading the parking directory of {}", root.display()))?;
    let members = workspace_members(&root, membership.as_ref(), &parked);
    let root_is_member = members.iter().any(|member| canonical(&member.path) == canonical(&root));
    let root_repository = (!root_is_member && root.join(".git").exists()).then(|| root.clone());

    let any_policy = base.iter().any(|layer| mentions_llm_policy(&layer.document))
        || members.iter().any(|member| {
            member.entry.is_some_and(|entry| entry.llm_policy.is_some())
                || member_mentions_llm_policy(&member.path)
        })
        || root_repository.as_deref().is_some_and(member_mentions_llm_policy);
    if !any_policy {
        return Ok(None);
    }

    let shared: Vec<ConfigLayerView> =
        base.iter().filter(|layer| !is_repository_scope(layer)).cloned().collect();
    let current = canonical(&config_root);
    let governed = |id: &str, path: &Path, entry: Option<&RepositoryEntry>| {
        // The launch's own repository already has its full resolution (DB
        // repository layers included); every other member contributes its
        // in-tree layers.
        let layers = if canonical(path) == current {
            base.clone()
        } else {
            layers_for_member(&shared, member_repository_layers(path)?)
        };
        let mut repo = GovernedRepo::new(id).with_path(path.display().to_string());
        if let Some(url) = origin_url(path).or_else(|| entry.map(|entry| entry.url.clone())) {
            repo = repo.with_remote(url);
        }
        repo.policy_layers = repo_policy_layers_from_views(&layers, Some(id))
            .map_err(|e| anyhow::anyhow!("repository LLM policy of {id}: {e}"))?;
        // The membership file's entry, read from the working tree: narrowing
        // only (an enrolled revision is what would make it trusted).
        if let Some(policy) = entry.and_then(|entry| entry.llm_policy.clone()) {
            repo.policy_layers.push(RepoPolicyLayer::new(
                ScopeRef::new(MEMBERSHIP_SCOPE, ConfigScopeTier::Untrusted),
                policy,
            ));
        }
        anyhow::Ok(repo)
    };
    let mut workspace_repositories = Vec::new();
    for member in &members {
        workspace_repositories.push(governed(&member.id, &member.path, member.entry)?);
    }
    let workspace_root_repository = match &root_repository {
        Some(root) => Some(governed(&member_id(root, root), root, None)?),
        None => None,
    };

    let registry = AccountRegistry::new(credentials_config.clone());
    let configured_accounts = match registry.load().await {
        Ok(()) => registry
            .all_accounts()
            .await
            .iter()
            .map(ConfiguredAccount::from_account)
            .collect(),
        // An unreadable registry permits no account; whether that is fatal is
        // decided by the policy (an unrestricted one still launches on ambient
        // credentials). The load error itself is never rendered: it can quote
        // a line of `accounts.toml`.
        Err(_) => Vec::new(),
    };
    // SDS7: every custom provider the configuration defines
    // (`[llm-providers.<id>]`) is an account too (`custom:<id>`), so a
    // policy naming one can be satisfied by the self-hosted model. A
    // malformed `[llm-providers]` table adds none and is reported.
    let custom = ah_config_types::custom_llm_providers::CustomLlmProviders::from_layers(
        base.iter()
            .map(|layer| (layer.scope.tag.as_str(), layer.scope.tier, &layer.document)),
    )
    .unwrap_or_else(|error| {
        tracing::warn!(error = %error, "ignoring an invalid [llm-providers] configuration");
        Default::default()
    });
    for ignored in custom.ignored() {
        tracing::warn!(target: "ah_audit", "{ignored}");
    }
    let configured_accounts =
        ah_credentials::routing::with_custom_provider_accounts(configured_accounts, custom.ids());

    let inputs = RepoLlmPolicyInputs {
        workspace_repositories,
        parked,
        history_exposed,
        role,
        routing: routing_layers_from_views(&shared)
            .map_err(|e| anyhow::anyhow!("credentials.routing: {e}"))?,
        manager_policy: manager_llm_policy_from_views(&shared)
            .map_err(|e| anyhow::anyhow!("manager_agent.llm-policy: {e}"))?,
        workspace_root_repository,
        configured_accounts,
        requested_account: None,
    };
    Ok(Some((root, inputs)))
}

/// A policy that restricts nothing over a machine with no configured account
/// is no policy at all: the launch runs on ambient credentials as before RAR3.
/// (The resolver reports "no permitted account" because there is no account,
/// not because any repository excludes one.)
fn unrestricted_without_accounts(inputs: &RepoLlmPolicyInputs, error: &ContractError) -> bool {
    matches!(error, ContractError::DisjointRepositoryLlmPolicy(error)
        if inputs.configured_accounts.is_empty() && error.restricting_repositories().is_empty())
}

/// The repository LLM policy inputs `ah execution-profile preview` resolves a
/// local preview with: the governed repositories visible from `start`, as
/// [`resolve_launch_repo_policy`] reads them. `None` when no policy applies.
pub async fn preview_policy_inputs(
    start: &Path,
    credentials_config: &CredentialsConfig,
) -> anyhow::Result<Option<RepoLlmPolicyInputs>> {
    let Some((_, inputs)) = launch_policy_inputs(
        start,
        credentials_config,
        Vec::new(),
        SessionRole::Implementation,
    )
    .await?
    else {
        return Ok(None);
    };
    match resolve_session_llm_policy(&inputs, None, None) {
        Err(error) if unrestricted_without_accounts(&inputs, &error) => Ok(None),
        _ => Ok(Some(inputs)),
    }
}

/// The process's credentials configuration (`$AH_HOME`, else the effective
/// Agent Harbor configuration directory), for auxiliary commands that have no
/// launcher of their own to read it.
pub fn process_credentials_config() -> anyhow::Result<CredentialsConfig> {
    let base_config_dir = ah_core::ah_base_config_dir()
        .context("could not determine the Agent Harbor configuration directory")?;
    Ok(CredentialsConfig::default().with_base_config_dir(base_config_dir))
}

/// Resolve the repository LLM policy of a launch in `start` (`RAR-AREQ4`).
///
/// `Ok(None)` when no policy applies (see [`launch_policy_inputs`]), or when
/// the governed repositories restrict nothing and no account is configured (an
/// unrestricted launch on ambient credentials, as before). A disjoint governed
/// set is an error naming the restricting repositories — the launch fails
/// closed.
pub async fn resolve_launch_repo_policy(
    start: &Path,
    credentials_config: &CredentialsConfig,
) -> anyhow::Result<Option<LaunchRepoPolicy>> {
    let Some((session_root, inputs)) = launch_policy_inputs(
        start,
        credentials_config,
        Vec::new(),
        SessionRole::Implementation,
    )
    .await?
    else {
        return Ok(None);
    };
    // The account is chosen afterwards by credential selection under this
    // policy (strategy, health, preferred tiers), so none is bound here.
    match resolve_session_llm_policy(&inputs, None, None) {
        Ok(session) => Ok(Some(LaunchRepoPolicy {
            session_root,
            session,
        })),
        Err(error) if unrestricted_without_accounts(&inputs, &error) => Ok(None),
        Err(error) => Err(anyhow::Error::new(error)).with_context(|| {
            format!(
                "the repositories visible from {} have no LLM account in common",
                start.display()
            )
        }),
    }
}

/// Resolve the repository LLM policy of a **remote-mode** launch in `start`
/// in the portable form its capture session carries to the remote LLM proxy
/// host (RLP-AREQ6, decision Q35 of
/// `specs/Remote-LLM-Proxy-Account-Selection.md` § The portable policy).
///
/// The governed repositories and their constraints are resolved exactly as
/// for a local launch ([`resolve_launch_repo_policy`]), but whether an
/// account satisfies them is the proxy host's to decide over its own
/// accounts: a device with no permitted account of its own (or none at all)
/// still sends the policy. What does not depend on accounts still fails
/// here: providers that do not intersect, an unmatched repository under
/// `default-unmatched-policy = "deny"`, an invalid routing rule.
///
/// `Ok(None)` outside a workspace, or when the governed repositories
/// restrict nothing.
pub async fn resolve_launch_remote_policy(
    start: &Path,
    credentials_config: &CredentialsConfig,
) -> anyhow::Result<Option<PortableRepoLlmPolicy>> {
    let Some((_, inputs)) = launch_policy_inputs(
        start,
        credentials_config,
        Vec::new(),
        SessionRole::Implementation,
    )
    .await?
    else {
        return Ok(None);
    };
    let resolutions = match resolve_session_llm_policy(&inputs, None, None) {
        Ok(session) => session.policy.repositories,
        Err(ContractError::DisjointRepositoryLlmPolicy(error))
            if error.kind == DisjointRepoPolicyKind::NoPermittedAccount =>
        {
            error.repositories
        }
        Err(error) => {
            return Err(anyhow::Error::new(error)).with_context(|| {
                format!(
                    "the repositories visible from {} have no LLM provider or policy in common",
                    start.display()
                )
            });
        }
    };
    let policy = PortableRepoLlmPolicy::from_resolutions(&resolutions);
    Ok(policy.restricts().then_some(policy))
}

/// How `ah manager run` launches its Manager agent (`RAR-AREQ5`).
#[derive(Debug)]
pub enum ManagerLaunch {
    /// No repository LLM policy applies, or the full workspace has a common
    /// provider and account: the Manager launches on the workspace, and
    /// `ah agent start` selects (and enforces) its account like any session's.
    Workspace,
    /// The full workspace's policies are disjoint and
    /// `[manager_agent.llm-policy] triage-mode = "manifest-only"`: the Manager
    /// launches in a triage root holding only the workspace manifest, every
    /// member parked, on an account `[manager_agent.llm-policy]` permits,
    /// chosen by the launcher's admission-aware selection
    /// ([`triage_account`]).
    ManifestOnlyTriage(Box<LaunchRepoPolicy>),
}

/// Resolve how the Manager of `agent` (`claude`, `codex`, ...) launches on the
/// workspace visible from `start`.
///
/// A disjoint workspace without manifest-only triage — or one whose
/// `[manager_agent.llm-policy]` permits no account of `agent` — is an error:
/// the Manager would read every member's code, so it fails closed like any
/// session.
pub async fn resolve_manager_launch(
    start: &Path,
    credentials_config: &CredentialsConfig,
    agent: &str,
) -> anyhow::Result<ManagerLaunch> {
    let Some((session_root, inputs)) =
        launch_policy_inputs(start, credentials_config, Vec::new(), SessionRole::Manager).await?
    else {
        return Ok(ManagerLaunch::Workspace);
    };
    match resolve_session_llm_policy(&inputs, None, Some(agent)) {
        Ok(session) if session.manifest_only_triage => {
            let mut triage = LaunchRepoPolicy {
                session_root,
                session,
            };
            bind_triage_account(&mut triage, credentials_config, agent).await?;
            Ok(ManagerLaunch::ManifestOnlyTriage(Box::new(triage)))
        }
        Ok(_) => Ok(ManagerLaunch::Workspace),
        Err(error) if unrestricted_without_accounts(&inputs, &error) => {
            Ok(ManagerLaunch::Workspace)
        }
        Err(error) => Err(anyhow::Error::new(error)).with_context(|| {
            format!(
                "the Manager cannot launch on the workspace visible from {}",
                start.display()
            )
        }),
    }
}

/// Choose the account of the Manager's manifest-only triage launch through
/// the launcher's admission-aware selection, and record it as the session's
/// `associated_account`, which `ah manager run` hands to the Manager's launch
/// as `--account`.
///
/// The policy resolver binds the first account `[manager_agent.llm-policy]`
/// permits for `agent`; that is an implicit choice, not the operator's
/// `--account`, so like every other implicit choice of the launcher it binds
/// no account at its concurrency bound and none the admission gate refused
/// (`specs/Credentials-Management.md` § Five-hour admission, "Every binding
/// path"; `MAS-INV2`, `MAS-INV7`). The launch reads the live sessions per
/// account (this device's daemon session registry and other devices' load)
/// and the accounts' usage windows as `ah agent start` would, and the
/// operator's `[credentials.selection]` and strategy.
///
/// When no launch-usable registry account of `agent` is permitted (none is
/// signed in here, or the permitted account is a custom provider), the
/// resolver's choice stands: there is no stored account to bound, and the
/// Manager's launch reports why it cannot use the one it is given.
async fn bind_triage_account(
    triage: &mut LaunchRepoPolicy,
    credentials_config: &CredentialsConfig,
    agent: &str,
) -> anyhow::Result<()> {
    let Ok(agent) = agent.parse::<ah_credentials::AgentSoftware>() else {
        return Ok(());
    };
    let registry = AccountRegistry::new(credentials_config.clone());
    if registry.load().await.is_err() {
        // The policy resolver read the same registry; an unreadable one
        // permits no stored account to choose among.
        return Ok(());
    }
    let (mut accounts, _) = crate::agent::account_resolution::launch_usable_accounts(
        credentials_config,
        registry.accounts_for_agent(&agent).await,
    )
    .await;
    // Most recently used first, as the launcher's account resolution orders
    // them for its strategies.
    accounts.sort_by(|a, b| b.last_used.cmp(&a.last_used));
    let affinity = crate::agent::session_affinity::LaunchAccountAffinity::open(
        crate::agent::session_affinity::LaunchAccountAffinity::daemon_db_path().as_deref(),
        None,
    )
    .await;
    let mut live = affinity.live_session_counts(None).await;
    affinity.add_other_devices_load(&mut live, agent).await;
    let limits = affinity.limit_snapshots().await;
    if let Some(account) = triage_account(
        credentials_config,
        &agent,
        &accounts,
        &triage.session.policy,
        &live,
        &limits,
    )
    .await?
    {
        triage.session.associated_account = Some(account);
    }
    Ok(())
}

/// The account a Manager in manifest-only triage binds among `accounts`
/// (the launch-usable registry accounts of `agent`, most recently used
/// first): the launcher's admission-aware selection
/// ([`crate::agent::credential_selection::select_credential_with_admission`])
/// over those `policy` (the triage policy of `[manager_agent.llm-policy]`)
/// permits, under `live_session_counts` and `limits`, so no account at its
/// concurrency bound and none the gate refused is chosen; its
/// `preferred-accounts` rank first. `None` when `policy` permits none of
/// `accounts`.
///
/// `ah manager run` is the operator's launch in a terminal, so it selects as
/// an interactive launch (an assumption pending approval, EWS9 S3): with no
/// account that can take it, it goes above a bound only by the logged
/// `cap_override` (or onto a refused account only by the gate's logged
/// override), and it never waits.
pub async fn triage_account(
    credentials_config: &CredentialsConfig,
    agent: &ah_credentials::AgentSoftware,
    accounts: &[ah_credentials::Account],
    policy: &EffectiveRepoLlmPolicy,
    live_session_counts: &ah_credentials::LiveSessionCounts,
    limits: &dyn ah_credentials::LimitSnapshotSource,
) -> anyhow::Result<Option<String>> {
    let permitted: Vec<ah_credentials::Account> = accounts
        .iter()
        .filter(|account| policy.permits(&ConfiguredAccount::from_account(account)))
        .cloned()
        .collect();
    if permitted.is_empty() {
        return Ok(None);
    }
    let selected = crate::agent::credential_selection::select_credential_with_admission(
        credentials_config,
        agent,
        &permitted,
        Some(policy),
        live_session_counts,
        limits,
        ah_credentials::LaunchClass::Interactive,
    )
    .await
    .context("choosing the account of the Manager's manifest-only triage")?;
    tracing::info!(
        account = %selected.account.name,
        agent = %agent.cli_arg(),
        reason = %selected.reason,
        "Bound the Manager's manifest-only triage account"
    );
    Ok(Some(selected.account.name))
}

/// The workspace files a Manager in manifest-only triage reads: the workspace
/// file and the membership file (project names and descriptions, repository
/// ids and their policies) — never a member's working tree.
const MANIFEST_FILES: [&str; 2] = [".agents/workspace.toml", DEFAULT_MEMBERSHIP_PATH];

/// Prepare a Manager's manifest-only triage session root at `triage_root`
/// (an empty directory): a copy of `workspace_root`'s manifest files and
/// nothing else, so no member working tree is in the Manager's view. Returns
/// the files copied.
///
/// The developer's workspace is not touched: parking renames repositories of a
/// disposable session instance, never of a live checkout
/// (`specs/Workspace-Repositories.md` §"Preparing a session view").
pub fn prepare_manifest_only_triage_root(
    workspace_root: &Path,
    triage_root: &Path,
) -> anyhow::Result<Vec<PathBuf>> {
    let mut copied = Vec::new();
    for file in MANIFEST_FILES {
        let from = workspace_root.join(file);
        if !from.is_file() {
            continue;
        }
        let to = triage_root.join(file);
        if let Some(parent) = to.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("creating {}", parent.display()))?;
        }
        std::fs::copy(&from, &to)
            .with_context(|| format!("copying {} to {}", from.display(), to.display()))?;
        copied.push(to);
    }
    Ok(copied)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[serial_test::parallel(env)]
    fn t_member_layers_sit_below_the_invocation_scopes() {
        use ah_config_types::policy_floor::{ConfigScopeTier, ScopeRef};
        let view = |tag: &str| ConfigLayerView {
            scope: ScopeRef::new(tag, ConfigScopeTier::Configured),
            origin: None,
            document: serde_json::json!({}),
        };
        let shared = vec![
            view("system"),
            view("user"),
            view("environment"),
            view("command-line"),
        ];
        let merged = layers_for_member(&shared, vec![view("repo"), view("repo-user")]);
        let tags: Vec<&str> = merged.iter().map(|l| l.scope.tag.as_str()).collect();
        assert_eq!(
            tags,
            [
                "system",
                "user",
                "repo",
                "repo-user",
                "environment",
                "command-line"
            ]
        );
        assert!(mentions_llm_policy(&serde_json::json!({
            "repositories": { "x": { "llm-policy": { "allowed-accounts": ["a"] } } }
        })));
        assert!(!mentions_llm_policy(
            &serde_json::json!({ "repo": { "name": "x" } })
        ));
    }

    fn write(path: &Path, text: &str) {
        std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        std::fs::write(path, text).expect("write");
    }

    /// RAR3 launch wiring: the governed repositories of a launch are the
    /// workspace members visible from its working directory, read from their
    /// in-tree `[repo.llm-policy]`, minus the members parked in
    /// `<session-root>/.ah-parked/`; `resolve_account` then selects within the
    /// policy.
    #[tokio::test]
    #[serial_test::serial(env)]
    async fn test_launch_policy_governs_visible_members_and_excludes_parked_ones() {
        let _env = crate::test_env::EnvSnapshot::take();
        use crate::agent::account_resolution::{
            AccountResolutionConfig, ResolvedCredentials, resolve_account,
        };
        use ah_credentials::{Account, AccountStatus, AgentSoftware};
        let log = ah_credentials::test_utils::TestLog::new(
            "test_launch_policy_governs_visible_members_and_excludes_parked_ones",
        );
        // A private user configuration: nothing outside the fixture contributes.
        let ah_home = tempfile::tempdir().expect("ah home");
        std::env::set_var("AH_HOME", ah_home.path());
        let workspace = tempfile::tempdir().expect("workspace");
        let root = dunce::canonicalize(workspace.path()).expect("canonical root");
        for (id, accounts) in [
            ("repo-company-a", Some("company-a-claude")),
            ("repo-personal", Some("personal-claude")),
            ("repo-shared-oss", None),
        ] {
            std::fs::create_dir_all(root.join(id).join(".git")).expect("member");
            if let Some(account) = accounts {
                write(
                    &root.join(id).join(".agents/config.toml"),
                    &format!("[repo.llm-policy]\nallowed-accounts = [\"{account}\"]\n"),
                );
            }
        }
        let credentials = CredentialsConfig {
            ah_home_override: Some(ah_home.path().to_path_buf()),
            ..CredentialsConfig::default()
        };
        let registry = AccountRegistry::new(credentials.clone());
        registry.load().await.ok();
        for name in ["personal-claude", "company-a-claude"] {
            let mut account = Account::new(name.to_string(), AgentSoftware::Claude);
            account.status = AccountStatus::Active;
            registry.add_account(account.clone()).await.expect("add");
            ah_credentials::storage::write_account_credentials(
                &credentials,
                &account,
                &serde_json::json!({ "api_key": format!("test-key-{name}") }),
                None,
                None,
            )
            .await
            .expect("credentials");
        }
        registry.save().await.expect("save");
        let start = root.join("repo-company-a");

        // The full workspace is disjoint: the launch fails closed.
        let error = resolve_launch_repo_policy(&start, &credentials)
            .await
            .expect_err("a disjoint workspace refuses the launch");
        log.append(format!("full workspace: {error:#}"));
        let rendered = format!("{error:#}");
        assert!(
            rendered.contains("disjoint-repository-llm-policy"),
            "{rendered}"
        );
        assert!(rendered.contains("repo-company-a") && rendered.contains("repo-personal"));

        // Parking repo-personal reduces the governed set.
        ah_execution_profiles::park_repositories(&root, &["repo-personal"]).expect("park");
        let resolved = resolve_launch_repo_policy(&start, &credentials)
            .await
            .expect("resolves")
            .expect("a policy applies");
        log.append(format!(
            "reduced: {:?}",
            resolved.session.remaining_repositories
        ));
        assert_eq!(resolved.session_root, root);
        assert_eq!(
            resolved.session.remaining_repositories,
            vec!["repo-company-a".to_string(), "repo-shared-oss".to_string()]
        );
        assert_eq!(
            resolved.session.parked_repositories,
            vec!["repo-personal".to_string()]
        );
        assert_eq!(
            resolved.policy().allowed_accounts,
            vec!["company-a-claude".to_string()]
        );

        let resolution = AccountResolutionConfig {
            explicit_account: None,
            agent: AgentSoftware::Claude,
            allow_interactive: false,
            task_account_hint: None,
            repo_policy: Some(resolved.policy().clone()),
            live_session_counts: Default::default(),
            limit_snapshots: crate::agent::account_resolution::no_limit_snapshots(),
            persisted_affinity: None,
        };
        match resolve_account(&credentials, &resolution).await.expect("resolves") {
            ResolvedCredentials::Account(account) => assert_eq!(account.name, "company-a-claude"),
            ResolvedCredentials::EnvironmentFallback => panic!("expected company-a-claude"),
        }
        let explicit = AccountResolutionConfig {
            explicit_account: Some("personal-claude".to_string()),
            ..resolution
        };
        assert!(resolve_account(&credentials, &explicit).await.is_err());

        // Negative control: outside any workspace no policy applies.
        let elsewhere = tempfile::tempdir().expect("elsewhere");
        assert!(
            resolve_launch_repo_policy(elsewhere.path(), &credentials)
                .await
                .expect("no workspace")
                .is_none()
        );
    }

    /// RLP-AREQ6, decision Q35: in remote mode the device sends the governed
    /// repositories' constraints whatever accounts it has — here none, where
    /// a local launch fails closed — and the proxy host's evaluation of them
    /// admits exactly its permitted accounts. What does not depend on
    /// accounts (providers that do not intersect) still fails on the device.
    #[tokio::test]
    #[serial_test::serial(env)]
    async fn test_remote_launch_policy_is_sent_whatever_accounts_the_device_has() {
        let _env = crate::test_env::EnvSnapshot::take();
        let log = ah_credentials::test_utils::TestLog::new(
            "test_remote_launch_policy_is_sent_whatever_accounts_the_device_has",
        );
        let ah_home = tempfile::tempdir().expect("ah home");
        std::env::set_var("AH_HOME", ah_home.path());
        let workspace = tempfile::tempdir().expect("workspace");
        let root = dunce::canonicalize(workspace.path()).expect("canonical root");
        for (id, policy) in [
            (
                "repo-company-a",
                Some(
                    "[repo.llm-policy]\nallowed-providers = [\"anthropic\"]\n\
                     allowed-accounts = [\"company-a-claude\"]\n",
                ),
            ),
            ("repo-shared-oss", None),
        ] {
            std::fs::create_dir_all(root.join(id).join(".git")).expect("member");
            if let Some(policy) = policy {
                write(&root.join(id).join(".agents/config.toml"), policy);
            }
        }
        // The device holds no account at all.
        let credentials = CredentialsConfig {
            ah_home_override: Some(ah_home.path().to_path_buf()),
            ..CredentialsConfig::default()
        };
        let start = root.join("repo-company-a");
        let local = resolve_launch_repo_policy(&start, &credentials)
            .await
            .expect_err("a local launch without a permitted account fails closed");
        log.append(format!("local: {local:#}"));

        let portable = resolve_launch_remote_policy(&start, &credentials)
            .await
            .expect("the remote policy resolves")
            .expect("it restricts");
        log.append(format!("portable: {portable:?}"));
        let ids: Vec<&str> = portable.repositories.iter().map(|r| r.id.as_str()).collect();
        assert_eq!(ids, ["repo-company-a", "repo-shared-oss"]);
        assert_eq!(
            portable.repositories[0].account_sets,
            vec![vec!["company-a-claude".to_string()]]
        );
        // The proxy host's accounts decide.
        let proxy_host = [
            ConfiguredAccount::new(
                "claude",
                "company-a-claude",
                Some(ah_credentials::config::UpstreamLlmProvider::Anthropic),
            ),
            ConfiguredAccount::new(
                "claude",
                "personal-claude",
                Some(ah_credentials::config::UpstreamLlmProvider::Anthropic),
            ),
        ];
        let effective = portable.evaluate(&proxy_host).expect("permitted on the proxy host");
        assert_eq!(effective.permitted_accounts, vec![proxy_host[0].clone()]);

        // Providers that do not intersect fail on the device.
        write(
            &root.join("repo-shared-oss/.agents/config.toml"),
            "[repo.llm-policy]\nallowed-providers = [\"openai\"]\n",
        );
        let error = resolve_launch_remote_policy(&start, &credentials)
            .await
            .expect_err("no common provider");
        assert!(
            format!("{error:#}").contains("disjoint-repository-llm-policy"),
            "{error:#}"
        );

        // Outside any workspace no policy is sent.
        let elsewhere = tempfile::tempdir().expect("elsewhere");
        assert!(
            resolve_launch_remote_policy(elsewhere.path(), &credentials)
                .await
                .expect("no workspace")
                .is_none()
        );
    }

    /// A workspace whose membership file (`.agents/projects.toml`) gives its
    /// members ids that are not their directory names — `company-a` is nested
    /// at `libs/company-a` and restricted only by its membership entry — plus
    /// the two registered Claude accounts. Sets `AH_HOME` to `ah_home`.
    async fn membership_workspace(
        ah_home: &Path,
    ) -> (tempfile::TempDir, PathBuf, CredentialsConfig) {
        use ah_credentials::{Account, AccountStatus, AgentSoftware};
        std::env::set_var("AH_HOME", ah_home);
        let workspace = tempfile::tempdir().expect("workspace");
        let root = dunce::canonicalize(workspace.path()).expect("canonical root");
        std::fs::create_dir_all(root.join(".ah-workspace")).expect("marker");
        for path in ["personal-checkout", "libs/company-a", "oss"] {
            std::fs::create_dir_all(root.join(path).join(".git")).expect("member");
        }
        write(
            &root.join("personal-checkout/.agents/config.toml"),
            "[repo.llm-policy]\nallowed-accounts = [\"personal-claude\"]\n",
        );
        write(
            &root.join(".agents/projects.toml"),
            "[repositories.personal]\npath = \"personal-checkout\"\n\
             url = \"https://example.invalid/personal.git\"\n\n\
             [repositories.company-a]\npath = \"libs/company-a\"\n\
             url = \"https://example.invalid/company-a.git\"\n\n\
             [repositories.company-a.llm-policy]\nallowed-accounts = [\"company-a-claude\"]\n\n\
             [repositories.shared-oss]\npath = \"oss\"\nurl = \"https://example.invalid/oss.git\"\n\n\
             [projects.web]\ndescription = \"The web product\"\nrepositories = [\"company-a\", \"shared-oss\"]\n",
        );
        let credentials = CredentialsConfig {
            ah_home_override: Some(ah_home.to_path_buf()),
            ..CredentialsConfig::default()
        };
        let registry = AccountRegistry::new(credentials.clone());
        registry.load().await.ok();
        for name in ["personal-claude", "company-a-claude"] {
            let mut account = Account::new(name.to_string(), AgentSoftware::Claude);
            account.status = AccountStatus::Active;
            registry.add_account(account.clone()).await.expect("add");
            ah_credentials::storage::write_account_credentials(
                &credentials,
                &account,
                &serde_json::json!({ "api_key": format!("test-key-{name}") }),
                None,
                None,
            )
            .await
            .expect("credentials");
        }
        registry.save().await.expect("save");
        (workspace, root, credentials)
    }

    /// RAR3: a launch's governed repositories carry the ids the workspace
    /// membership file gives them (the ids `[repositories.<id>.llm-policy]`
    /// and `.ah-parked/<repo-id>` use), including a nested member, and the
    /// membership entry's own `llm-policy` restricts its repository.
    #[tokio::test]
    #[serial_test::serial(env)]
    async fn test_launch_policy_keys_members_by_membership_id_and_honours_membership_policy() {
        let _env = crate::test_env::EnvSnapshot::take();
        let log = ah_credentials::test_utils::TestLog::new(
            "test_launch_policy_keys_members_by_membership_id_and_honours_membership_policy",
        );
        let ah_home = tempfile::tempdir().expect("ah home");
        let (_workspace, root, credentials) = membership_workspace(ah_home.path()).await;
        let start = root.join("libs/company-a");

        let (_, inputs) = launch_policy_inputs(
            &start,
            &credentials,
            Vec::new(),
            SessionRole::Implementation,
        )
        .await
        .expect("inputs")
        .expect("a policy applies");
        let ids: Vec<&str> =
            inputs.workspace_repositories.iter().map(|repo| repo.id.as_str()).collect();
        log.append(format!("member ids: {ids:?}"));
        assert_eq!(ids, ["company-a", "personal", "shared-oss"]);
        let error = resolve_launch_repo_policy(&start, &credentials)
            .await
            .expect_err("personal and company-a are disjoint");
        let rendered = format!("{error:#}");
        log.append(format!("full workspace: {rendered}"));
        assert!(
            rendered.contains("disjoint-repository-llm-policy"),
            "{rendered}"
        );

        // Parking `personal` (from its own directory, under its id) reduces the
        // governed set to the membership-restricted company-a and shared-oss.
        ah_execution_profiles::park_repository_at(
            &root,
            "personal",
            Path::new("personal-checkout"),
        )
        .expect("park");
        let resolved = resolve_launch_repo_policy(&start, &credentials)
            .await
            .expect("resolves")
            .expect("a policy applies");
        log.append(format!("reduced: {:?}", resolved.session));
        assert_eq!(
            resolved.session.remaining_repositories,
            ["company-a", "shared-oss"]
        );
        assert_eq!(resolved.session.parked_repositories, ["personal"]);
        assert_eq!(resolved.policy().allowed_accounts, ["company-a-claude"]);

        // Negative control: without the membership file the members fall back
        // to directory names, the nested company-a is not found and its
        // membership restriction is lost.
        std::fs::remove_file(root.join(".agents/projects.toml")).expect("remove");
        let unkeyed = resolve_launch_repo_policy(&start, &credentials)
            .await
            .expect("resolves")
            .expect("the parked personal checkout still mentions llm-policy");
        assert_eq!(unkeyed.session.remaining_repositories, ["oss"]);
        assert!(
            unkeyed.policy().allowed_accounts.contains(&"personal-claude".to_string()),
            "{:?}",
            unkeyed.policy().allowed_accounts
        );
    }

    /// RAR3 (`RAR-AREQ5`): `ah manager run` on a workspace whose repositories
    /// are disjoint launches its Manager in manifest-only triage — in a root
    /// holding only the workspace manifest, on the account
    /// `[manager_agent.llm-policy]` permits — and launches on the workspace
    /// itself once the workspace is compatible.
    #[tokio::test]
    #[serial_test::serial(env)]
    async fn test_manager_run_triages_a_disjoint_workspace_from_its_manifest_only() {
        let _env = crate::test_env::EnvSnapshot::take();
        let log = ah_credentials::test_utils::TestLog::new(
            "test_manager_run_triages_a_disjoint_workspace_from_its_manifest_only",
        );
        let ah_home = tempfile::tempdir().expect("ah home");
        let (_workspace, root, credentials) = membership_workspace(ah_home.path()).await;
        let manager_policy = |mode: &str| {
            write(
                &ah_home.path().join("config.toml"),
                &format!(
                    "[manager_agent.llm-policy]\ntriage-mode = \"{mode}\"\n\
                     allowed-accounts = [\"company-a-claude\"]\n"
                ),
            )
        };
        manager_policy("manifest-only");
        let args = crate::manager::ManagerRunArgs {
            description: vec!["add a feature".to_string()],
            mode: "opaque".to_string(),
            agent: "claude".to_string(),
            model: None,
            workspace: None,
            dry_run: false,
            non_interactive: true,
            online: false,
            service: None,
        };

        let launch = resolve_manager_launch(&root, &credentials, "claude")
            .await
            .expect("the Manager triages");
        let ManagerLaunch::ManifestOnlyTriage(triage) = &launch else {
            panic!("expected manifest-only triage, got {launch:?}");
        };
        log.append(format!("triage: {:?}", triage.session));
        assert!(triage.session.manifest_only_triage);
        assert!(triage.session.remaining_repositories.is_empty());
        assert_eq!(
            triage.session.parked_repositories,
            ["company-a", "personal", "shared-oss"]
        );
        assert_eq!(
            triage.session.associated_account.as_deref(),
            Some("company-a-claude")
        );
        let (command, triage_root) =
            args.manager_agent_command("PROMPT", &root, &launch).expect("command");
        let triage_root = triage_root.expect("a triage root");
        let argv: Vec<String> =
            command.get_args().map(|arg| arg.to_string_lossy().into_owned()).collect();
        log.append(format!("argv: {argv:?}"));
        let after =
            |flag: &str| argv.iter().position(|arg| arg == flag).map(|i| argv[i + 1].clone());
        assert_eq!(after("--account").as_deref(), Some("company-a-claude"));
        assert_eq!(after("--working-copy").as_deref(), Some("in-place"));
        assert!(after("--prompt").expect("prompt").contains("Manifest-only triage"));
        assert_eq!(command.get_current_dir(), Some(triage_root.path()));
        // Only the manifest is in the Manager's view: no member working tree.
        let entries: Vec<String> = std::fs::read_dir(triage_root.path())
            .expect("read")
            .map(|entry| entry.expect("entry").file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(entries, [".agents"]);
        assert!(triage_root.path().join(".agents/projects.toml").is_file());
        for member in ["personal-checkout", "libs", "oss"] {
            assert!(!triage_root.path().join(member).exists(), "{member}");
        }
        // The developer's workspace was not touched.
        assert!(root.join("personal-checkout/.git").exists());
        assert!(!root.join(".ah-parked").exists());

        // Without manifest-only triage the Manager would read every member:
        // it fails closed like any session.
        manager_policy("intersection");
        let refused = resolve_manager_launch(&root, &credentials, "claude")
            .await
            .expect_err("a disjoint workspace refuses the Manager");
        assert!(
            format!("{refused:#}").contains("disjoint-repository-llm-policy"),
            "{refused:#}"
        );

        // A compatible workspace: the Manager launches on it, and
        // `ah agent start` selects its account.
        manager_policy("manifest-only");
        ah_execution_profiles::park_repository_at(
            &root,
            "personal",
            Path::new("personal-checkout"),
        )
        .expect("park");
        let launch = resolve_manager_launch(&root, &credentials, "claude").await.expect("launches");
        assert!(matches!(launch, ManagerLaunch::Workspace), "{launch:?}");
        let (command, triage_root) =
            args.manager_agent_command("PROMPT", &root, &launch).expect("command");
        assert!(triage_root.is_none());
        assert_eq!(command.get_current_dir(), Some(root.as_path()));
        assert!(!command.get_args().any(|arg| arg == "--account"));
    }

    /// RAR3 auxiliary surface: ask-expert sends a brief only to an allowed
    /// provider, and through a browser profile named after a permitted account
    /// when the governed repositories restrict accounts.
    #[test]
    #[serial_test::parallel(env)]
    fn t_ask_expert_respects_repository_policy() {
        use crate::cloud_coding::{ChatService, check_ask_expert_repo_policy};
        use ah_config_types::policy_floor::{ConfigScopeTier, ScopeRef};
        use ah_credentials::config::{RepoLlmPolicyConfig, UpstreamLlmProvider};
        let accounts = vec![
            ConfiguredAccount::new(
                "claude",
                "company-a-claude",
                Some(UpstreamLlmProvider::Anthropic),
            ),
            ConfiguredAccount::new("codex", "personal-codex", Some(UpstreamLlmProvider::Openai)),
        ];
        let restricted = |policy: RepoLlmPolicyConfig| {
            ah_credentials::config::resolve_effective_repo_llm_policy(
                &[GovernedRepo::new("repo-company-a")
                    .with_layer(ScopeRef::new("user", ConfigScopeTier::Configured), policy)],
                &[],
                &accounts,
            )
            .expect("permits company-a-claude")
        };
        let anthropic_only = restricted(RepoLlmPolicyConfig {
            allowed_providers: Some(vec!["anthropic".to_string()]),
            ..RepoLlmPolicyConfig::default()
        });
        assert!(
            check_ask_expert_repo_policy(ChatService::Claude, "default", &anthropic_only).is_ok()
        );
        let refused =
            check_ask_expert_repo_policy(ChatService::ChatGpt, "default", &anthropic_only)
                .expect_err("openai is not allowed");
        assert!(refused.to_string().contains("disjoint-repository-llm-policy"));

        let account_only = restricted(RepoLlmPolicyConfig {
            allowed_accounts: Some(vec!["company-a-claude".to_string()]),
            ..RepoLlmPolicyConfig::default()
        });
        assert!(account_only.restricts_accounts());
        assert!(
            check_ask_expert_repo_policy(ChatService::Claude, "default", &account_only).is_err()
        );
        assert!(
            check_ask_expert_repo_policy(ChatService::Claude, "company-a-claude", &account_only)
                .is_ok()
        );
        // The profile names a permitted account of a different provider.
        assert!(
            check_ask_expert_repo_policy(ChatService::Gemini, "company-a-claude", &account_only)
                .is_err()
        );
    }

    // =========================================================================
    // SEL-T-136 at the Manager's manifest-only triage launch (EWS9 S3,
    // MUT-120). The account the triage binds reaches the Manager's launch as
    // `--account`, which that launch treats as named and leaves outside the
    // bound, so the triage itself chooses through the launcher's
    // admission-aware selection: never the first permitted account when it is
    // at its concurrency bound (the configured `max-concurrent-per-account`,
    // 2 when unset as here) or refused by the 5-hour or the weekly gate; a
    // lone permitted account at its bound only by the logged `cap_override`.
    //
    // No mocks: the production selection library over readings seeded in
    // memory, the policy resolved by the production resolver, and a temporary
    // AH home for the rotation state.
    // =========================================================================

    /// A policy permitting exactly `names` (in that order), resolved over
    /// those accounts.
    fn triage_policy(accounts: &[ah_credentials::Account]) -> EffectiveRepoLlmPolicy {
        let configured: Vec<ConfiguredAccount> =
            accounts.iter().map(ConfiguredAccount::from_account).collect();
        ah_credentials::config::resolve_effective_repo_llm_policy(
            &[GovernedRepo::new("company-a").with_layer(
                ScopeRef::new("workspace-file", ConfigScopeTier::Configured),
                ah_credentials::config::RepoLlmPolicyConfig {
                    allowed_accounts: Some(accounts.iter().map(|a| a.name.clone()).collect()),
                    ..Default::default()
                },
            )],
            &[],
            &configured,
        )
        .expect("permits the accounts")
    }

    /// The triage's account among `accounts` under `live` and `limits`, with
    /// what it logged at WARN.
    async fn triage_logged(
        config: &CredentialsConfig,
        accounts: &[ah_credentials::Account],
        live: &[(&str, u32)],
        limits: &ah_credentials::InMemoryLimitSnapshots,
    ) -> (String, String) {
        let policy = triage_policy(accounts);
        assert_eq!(
            policy.permitted_for_agent("claude").next().map(|a| a.name.as_str()),
            accounts.first().map(|a| a.name.as_str()),
            "vacuity: the resolver's own choice is the first account"
        );
        let live: ah_credentials::LiveSessionCounts =
            live.iter().map(|(name, count)| ((*name).to_string(), *count)).collect();
        let (chosen, logged) = crate::agent::credential_selection::warnings_while(triage_account(
            config,
            &ah_credentials::AgentSoftware::Claude,
            accounts,
            &policy,
            &live,
            limits,
        ))
        .await;
        (
            chosen.expect("the triage chooses").expect("a permitted account"),
            logged,
        )
    }

    /// The triage leaves its first permitted account when that account is at
    /// its bound, refused by the 5-hour gate or refused by the weekly gate,
    /// for the permitted account with room; control: with room the first
    /// permitted account is kept.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn the_manager_triage_account_keeps_the_cap_and_the_gate() {
        use crate::agent::credential_selection::binding_path_fixtures::*;
        let home = tempfile::tempdir().expect("tempdir");
        let config = CredentialsConfig {
            ah_home_override: Some(home.path().to_path_buf()),
            ..CredentialsConfig::default()
        };
        let cases: [(&str, u32, Option<&str>); 4] = [
            (
                "at the bound",
                2,
                Some(ah_credentials::CONCURRENCY_CAP_DEFERRED_CAUSE),
            ),
            ("refused by the 5-hour gate", 1, Some("five_hour_admission")),
            ("refused by the weekly gate", 1, Some("weekly_admission")),
            ("with room", 1, None),
        ];
        // Every case is decided and checked before the test fails, so a red
        // run names each case that went wrong.
        let mut decided = 0;
        let mut wrong = Vec::new();
        for (case, first_live, cause) in cases {
            let mut limits = ah_credentials::InMemoryLimitSnapshots::new();
            let first = match cause {
                Some("five_hour_admission") => refused_by_the_five_hour_gate(&mut limits, "first"),
                Some("weekly_admission") => refused_by_the_weekly_gate(&mut limits, "first"),
                _ => with_room(&mut limits, "first"),
            };
            let accounts = [first, with_room(&mut limits, "second")];
            let live = [("first", first_live)];
            let counts: ah_credentials::LiveSessionCounts =
                live.iter().map(|(name, count)| ((*name).to_string(), *count)).collect();
            assert_eq!(
                scheduled_wait_cause(&config, &accounts[0], &counts, &limits).await,
                cause,
                "premise: {case}"
            );
            let (chosen, logged) = triage_logged(&config, &accounts, &live, &limits).await;
            let expected = if cause.is_some() { "second" } else { "first" };
            if chosen != expected || logged.contains("override") {
                wrong.push(format!(
                    "{case}: chose {chosen}, expected {expected}; {logged}"
                ));
            }
            decided += 1;
        }
        assert_eq!(decided, 4, "vacuity: every case was decided");
        assert!(wrong.is_empty(), "{wrong:#?}");
    }

    /// A lone permitted account at its bound is the triage's account only by
    /// the logged `cap_override`, never silently above its bound.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn the_manager_triage_goes_past_the_bound_only_by_the_logged_cap_override() {
        use crate::agent::credential_selection::binding_path_fixtures::*;
        let home = tempfile::tempdir().expect("tempdir");
        let config = CredentialsConfig {
            ah_home_override: Some(home.path().to_path_buf()),
            ..CredentialsConfig::default()
        };
        let mut limits = ah_credentials::InMemoryLimitSnapshots::new();
        let accounts = [with_room(&mut limits, "lone")];
        let (chosen, logged) = triage_logged(&config, &accounts, &[("lone", 2)], &limits).await;
        assert_eq!(chosen, "lone");
        let line = logged
            .lines()
            .find(|line| line.contains("cap_override"))
            .unwrap_or_else(|| panic!("no logged cap_override: {logged:?}"));
        assert!(
            line.contains("WARN") && line.contains("account=lone"),
            "{line}"
        );
    }

    /// FM2 Spec Changes record 23: a launch's workspace facts are the
    /// repositories the workspace includes, parked or not, and whether its
    /// view is a subset of it, read whether or not any policy restricts the
    /// workspace. Here no layer mentions a policy (so the launch resolves
    /// none), and the facts are still read: the whole view first, then with
    /// one member parked (still included, the view now a subset). Outside any
    /// workspace a launch includes nothing. A Manager's manifest-only triage
    /// root, which holds the manifest and no member, includes every member
    /// the manifest lists and its view is a subset.
    #[tokio::test]
    #[serial_test::serial(env)]
    async fn test_launch_workspace_facts_are_read_whether_or_not_a_policy_applies() {
        let _env = crate::test_env::EnvSnapshot::take();
        let log = ah_credentials::test_utils::TestLog::new(
            "test_launch_workspace_facts_are_read_whether_or_not_a_policy_applies",
        );
        let ah_home = tempfile::tempdir().expect("ah home");
        std::env::set_var("AH_HOME", ah_home.path());
        let credentials = CredentialsConfig {
            ah_home_override: Some(ah_home.path().to_path_buf()),
            ..CredentialsConfig::default()
        };
        let workspace = tempfile::tempdir().expect("workspace");
        let root = dunce::canonicalize(workspace.path()).expect("canonical root");
        std::fs::create_dir_all(root.join(".ah-workspace")).expect("marker");
        for member in ["repo-api", "repo-docs"] {
            std::fs::create_dir_all(root.join(member).join(".git")).expect("member");
        }
        let start = root.join("repo-api");
        assert!(
            launch_policy_inputs(
                &start,
                &credentials,
                Vec::new(),
                SessionRole::Implementation
            )
            .await
            .expect("inputs")
            .is_none(),
            "no layer mentions a repository LLM policy"
        );
        let whole = launch_workspace_facts(&start);
        log.append(format!("whole view: {whole:?}"));
        assert_eq!(
            whole,
            ah_domain_types::WorkspaceFacts {
                repositories: vec!["repo-api".to_string(), "repo-docs".to_string()],
                view_is_subset: false,
            }
        );

        ah_execution_profiles::park_repositories(&root, &["repo-docs"]).expect("park");
        let reduced = launch_workspace_facts(&start);
        log.append(format!("with repo-docs parked: {reduced:?}"));
        assert_eq!(
            reduced,
            ah_domain_types::WorkspaceFacts {
                repositories: vec!["repo-api".to_string(), "repo-docs".to_string()],
                view_is_subset: true,
            }
        );

        let elsewhere = tempfile::tempdir().expect("elsewhere");
        assert_eq!(
            launch_workspace_facts(elsewhere.path()),
            ah_domain_types::WorkspaceFacts::default()
        );

        let (_membership, membership_root, _) = membership_workspace(ah_home.path()).await;
        let triage = tempfile::tempdir().expect("triage root");
        prepare_manifest_only_triage_root(&membership_root, triage.path()).expect("triage root");
        let triage_facts = launch_workspace_facts(triage.path());
        log.append(format!("triage root: {triage_facts:?}"));
        assert_eq!(
            triage_facts,
            ah_domain_types::WorkspaceFacts {
                repositories: vec![
                    "company-a".to_string(),
                    "personal".to_string(),
                    "shared-oss".to_string(),
                ],
                view_is_subset: true,
            }
        );
    }

    /// FM2 Spec Changes record 23, through the launch's own recording
    /// (`LaunchAccountAffinity`): a launch in a workspace with `personal`
    /// parked records the workspace facts (every member, `personal`
    /// included, and a view that is a subset) beside the exposure set, which
    /// holds the governed repositories only, so the parked repository does
    /// not narrow which accounts may take the session over. No mocks: a real
    /// SQLite daemon database and the production policy resolution.
    #[tokio::test]
    #[serial_test::serial(env)]
    async fn test_a_launch_records_its_workspace_facts_beside_the_exposure_set() {
        use crate::agent::session_affinity::{LaunchAccountAffinity, provider_of};
        let _env = crate::test_env::EnvSnapshot::take();
        let log = ah_credentials::test_utils::TestLog::new(
            "test_a_launch_records_its_workspace_facts_beside_the_exposure_set",
        );
        let ah_home = tempfile::tempdir().expect("ah home");
        let (_workspace, root, credentials) = membership_workspace(ah_home.path()).await;
        ah_execution_profiles::park_repository_at(
            &root,
            "personal",
            Path::new("personal-checkout"),
        )
        .expect("park");
        let start = root.join("libs/company-a");
        let resolved = resolve_launch_repo_policy(&start, &credentials)
            .await
            .expect("resolves")
            .expect("a policy applies");

        let db_dir = tempfile::tempdir().expect("db dir");
        let db_path = db_dir.path().join("daemon.sqlite");
        let db =
            ah_local_db::Database::open_sqlite_path(&db_path, &ah_local_db::PoolConfig::default())
                .await
                .expect("daemon database");
        let tenant = ah_local_db::TenantContext::default();
        let store = ah_local_db::SessionStore::for_database(&db, &tenant);
        store
            .insert(&ah_local_db::SessionRecord::new(
                "r23b-launch",
                "provisioning",
                "2026-12-07T08:00:00Z",
            ))
            .await
            .expect("the session row");
        let launch =
            LaunchAccountAffinity::open(Some(db_path.as_path()), Some("r23b-launch")).await;
        let record = launch.record().await.expect("the launch reads its row");
        launch.record_workspace_facts(&record, &launch_workspace_facts(&start)).await;
        let account = ah_credentials::Account::new(
            "company-a-claude".to_string(),
            ah_credentials::AgentSoftware::Claude,
        );
        assert!(provider_of(&account).is_some());
        launch
            .record_launch(&record, &account, Some(resolved.policy()), &[])
            .await
            .expect("the launch records its binding");

        let row = store.get("r23b-launch").await.expect("read").expect("row");
        log.append(format!("row: {row:?}"));
        assert_eq!(
            row.workspace_facts,
            Some(ah_domain_types::WorkspaceFacts {
                repositories: vec![
                    "company-a".to_string(),
                    "personal".to_string(),
                    "shared-oss".to_string(),
                ],
                view_is_subset: true,
            }),
            "the facts name the parked repository"
        );
        assert_eq!(
            row.history_exposed_repositories,
            vec!["company-a".to_string(), "shared-oss".to_string()],
            "the exposure set is GovernedRepos(S): the parked repository is not in it"
        );
        assert_eq!(row.associated_account.as_deref(), Some("company-a-claude"));
    }
}
