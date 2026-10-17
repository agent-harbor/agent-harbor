// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A session's governed repositories and its repository LLM policy (RAR3).
//!
//! `specs/Credentials-Management.md` §"Intersection Over the Remaining
//! Repository Set and History Taint" is the normative text. For a session $S$:
//!
//! - $\text{RemainingRepos}(S)$ — the workspace repositories visible in the
//!   session's view: every member that is **not parked** in
//!   `<session-root>/.ah-parked/<repo-id>` and, when the contract carries a
//!   `repositories` grant, is inside it;
//! - $\text{HistoryExposedRepos}(S)$ — the repositories whose code already
//!   entered the transcript the session inherits (empty for a fresh session);
//! - $\text{GovernedRepos}(S) = \text{RemainingRepos}(S) \cup \text{HistoryExposedRepos}(S)$.
//!
//! [`resolve_session_llm_policy`] intersects the per-repository policies over
//! $\text{GovernedRepos}(S)$ with
//! [`ah_credentials::config::resolve_effective_repo_llm_policy`] and binds the
//! session's `associated_account`. A Manager session whose full workspace is
//! disjoint triages from the manifest only under `[manager_agent.llm-policy]`
//! (`triage-mode = "manifest-only"`, `RAR-AREQ5`): every member is parked and
//! none of their code is governed.
//!
//! Parking is a same-filesystem `rename(2)` into the session's parking
//! directory ([`park_repositories`];
//! `specs/Workspace-Repositories.md` §"Full workspace starting points and
//! session views"). The reverse does not exist: an agent cannot restore a
//! parked repository in place, and expanding a session's repository selection
//! is a new preparation with a new recorded contract
//! ([`crate::contract::ResolvedExecutionContract::restore_parked_repository_in_place`]).

use std::collections::BTreeSet;
use std::io;
use std::path::{Path, PathBuf};

use ah_credentials::config::{
    ConfiguredAccount, DefaultUnmatchedPolicy, DisjointRepoPolicyKind, EffectiveRepoLlmPolicy,
    GovernedRepo, ManagerLlmPolicyConfig, RoutingLayer, TriageMode, UpstreamLlmProvider,
    resolve_effective_repo_llm_policy,
};
use ah_credentials::routing::manager_policy_permits;
use serde::Serialize;

use crate::contract::ContractError;

/// The parking directory's name under a session root.
pub const PARKING_DIR: &str = ".ah-parked";

/// `<session-root>/.ah-parked`.
pub fn parking_dir(session_root: &Path) -> PathBuf {
    session_root.join(PARKING_DIR)
}

/// A repository id is one path component: it names `<session-root>/<id>` and
/// `<session-root>/.ah-parked/<id>`, so a separator or a `..` would let a
/// manifest entry move something outside the session root.
fn check_repository_id(id: &str) -> io::Result<()> {
    let bad = id.is_empty()
        || id == "."
        || id == ".."
        || id == PARKING_DIR
        || id.contains(['/', '\\', '\0']);
    if bad {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{id:?} is not a repository id that can be parked"),
        ));
    }
    Ok(())
}

/// The repositories parked in `session_root`: the entries of
/// `<session-root>/.ah-parked`. A session root without a parking directory has
/// parked nothing.
pub fn parked_repositories(session_root: &Path) -> io::Result<BTreeSet<String>> {
    let entries = match std::fs::read_dir(parking_dir(session_root)) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(BTreeSet::new()),
        Err(error) => return Err(error),
    };
    let mut parked = BTreeSet::new();
    for entry in entries {
        let name = entry?.file_name();
        let name = name.into_string().map_err(|name| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("parked entry {name:?} is not a UTF-8 repository id"),
            )
        })?;
        parked.insert(name);
    }
    Ok(parked)
}

/// Park `repositories` of a session instance whose ids are also their paths
/// under the session root: rename each `<session-root>/<id>` into
/// `<session-root>/.ah-parked/<id>` (see [`park_repository_at`]).
pub fn park_repositories<S: AsRef<str>>(session_root: &Path, repositories: &[S]) -> io::Result<()> {
    for id in repositories {
        let id = id.as_ref();
        park_repository_at(session_root, id, Path::new(id))?;
    }
    Ok(())
}

/// Park the member `id` of a session instance whose working tree is at
/// `<session-root>/<path>` (its membership-file `path`, which may be nested
/// and need not equal its id): rename it into
/// `<session-root>/.ah-parked/<id>`.
///
/// One `rename(2)` on the same filesystem, so the cost does not depend on
/// repository size. Parking must finish before the session root is published
/// and its first sandboxed command starts (the parking directory is a sandbox
/// hidden path, applied by path when each command starts). A repository
/// already parked is left as it is; one that is neither present nor parked is
/// an error, never silently skipped, because the contract that asked for the
/// parking would otherwise describe a view the session does not have. `path`
/// must be relative and stay inside the session root.
pub fn park_repository_at(session_root: &Path, id: &str, path: &Path) -> io::Result<()> {
    check_repository_id(id)?;
    let inside = path
        .components()
        .all(|component| matches!(component, std::path::Component::Normal(_)));
    if !inside || path.as_os_str().is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{} is not a path inside the session root", path.display()),
        ));
    }
    if parked_repositories(session_root)?.contains(id) {
        return Ok(());
    }
    let from = session_root.join(path);
    if !from.exists() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!(
                "repository {id} is neither at {} nor parked",
                from.display()
            ),
        ));
    }
    let parking = parking_dir(session_root);
    std::fs::create_dir_all(&parking)?;
    std::fs::rename(&from, parking.join(id))
}

/// The kind of session a contract launches, as far as repository LLM policy is
/// concerned.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum SessionRole {
    /// A session that reads repository code (an implementation agent, a
    /// reviewer, a forked or resumed session): it is governed by every
    /// repository it can see or has seen.
    #[default]
    Implementation,
    /// A Manager session receiving a task on a workspace. When the full
    /// workspace's policies are disjoint and `[manager_agent.llm-policy]
    /// triage-mode = "manifest-only"`, it triages from the manifest with every
    /// member parked (`RAR-AREQ5`).
    Manager,
}

/// What repository LLM policy resolution reads for one launch.
#[derive(Clone, Debug, Default)]
pub struct RepoLlmPolicyInputs {
    /// Every member repository of the session's workspace (parked or not), with
    /// its `[repo.llm-policy]` layers, in manifest order.
    pub workspace_repositories: Vec<GovernedRepo>,
    /// Members parked in the session root (see [`parked_repositories`]).
    pub parked: BTreeSet<String>,
    /// $\text{HistoryExposedRepos}(S)$: repository ids whose code is already in
    /// the transcript this session inherits (fork, resume, `--seed-from`,
    /// `--btw`). A fresh session has none.
    pub history_exposed: Vec<String>,
    /// Manager or implementation session.
    pub role: SessionRole,
    /// The `[credentials.routing]` layers, lowest precedence first.
    pub routing: Vec<RoutingLayer>,
    /// The effective trusted `[manager_agent.llm-policy]`.
    pub manager_policy: ManagerLlmPolicyConfig,
    /// The workspace's governing (root) repository, when it has one: the
    /// Manager's fallback policy in manifest-only triage when
    /// `[manager_agent.llm-policy]` names no providers or accounts.
    pub workspace_root_repository: Option<GovernedRepo>,
    /// Every configured credential account.
    pub configured_accounts: Vec<ConfiguredAccount>,
    /// An explicitly requested account (`--account`, a task's account), which
    /// must be permitted.
    pub requested_account: Option<String>,
}

impl RepoLlmPolicyInputs {
    /// Read the session root's parking directory into [`Self::parked`].
    pub fn with_session_root(mut self, session_root: &Path) -> io::Result<Self> {
        self.parked = parked_repositories(session_root)?;
        Ok(self)
    }

    fn workspace_repository(&self, id: &str) -> Option<&GovernedRepo> {
        self.workspace_repositories.iter().find(|repo| repo.id == id)
    }
}

/// A session's resolved repository LLM policy and the views it was resolved
/// over.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct SessionLlmPolicy {
    /// $\text{RemainingRepos}(S)$, in manifest order.
    pub remaining_repositories: Vec<String>,
    /// The session's cumulative history exposure once it runs: the inherited
    /// $\text{HistoryExposedRepos}(S)$ plus every remaining repository (the
    /// session's agent may read any of them into its transcript). This is the
    /// set a fork, resume or seeded continuation inherits, and it equals
    /// $\text{GovernedRepos}(S)$.
    pub history_exposed_repositories: Vec<String>,
    /// The members the session's preparation parks (everything outside
    /// $\text{RemainingRepos}(S)$).
    pub parked_repositories: Vec<String>,
    /// Whether this is a Manager in manifest-only triage (no member worktree is
    /// visible; `[manager_agent.llm-policy]` governs its account).
    pub manifest_only_triage: bool,
    /// The effective provider/account policy.
    pub policy: EffectiveRepoLlmPolicy,
    /// The account the session is bound to: the requested one, else the
    /// highest-ranked permitted account of the launch's agent.
    pub associated_account: Option<String>,
}

/// The governed set: remaining repositories first, then inherited history
/// repositories not already among them. A history repository is looked up in
/// the workspace for its policy layers; one the workspace no longer lists is
/// still governed (by its id and the routing rules), never dropped.
fn governed_repositories(
    inputs: &RepoLlmPolicyInputs,
    remaining: &[&GovernedRepo],
    history: &[String],
) -> Vec<GovernedRepo> {
    let mut governed: Vec<GovernedRepo> = remaining.iter().map(|repo| (*repo).clone()).collect();
    for id in history {
        if governed.iter().any(|repo| &repo.id == id) {
            continue;
        }
        governed.push(
            inputs
                .workspace_repository(id)
                .cloned()
                .unwrap_or_else(|| GovernedRepo::new(id.clone())),
        );
    }
    governed
}

fn dedup(ids: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::with_capacity(ids.len());
    for id in ids {
        if !out.contains(id) {
            out.push(id.clone());
        }
    }
    out
}

/// Resolve a session's repository LLM policy (`RAR-AREQ3`..`RAR-AREQ5`).
///
/// - `grant`: the contract's `repositories` grant, when it has one; members
///   outside it are not remaining (they are parked by the preparation).
/// - `agent`: the launch's agent spelling (`claude`, `codex`), when it names
///   one; the associated account is that agent's highest-ranked permitted
///   account.
///
/// Fails closed with [`ContractError::DisjointRepositoryLlmPolicy`] when the
/// governed repositories permit no common provider or configured account — the
/// Manager-in-manifest-only-triage case excepted — and with
/// [`ContractError::AccountNotPermitted`] when the requested account (or every
/// account of the launch's agent) is outside the permitted set.
pub fn resolve_session_llm_policy(
    inputs: &RepoLlmPolicyInputs,
    grant: Option<&[String]>,
    agent: Option<&str>,
) -> Result<SessionLlmPolicy, ContractError> {
    let remaining: Vec<&GovernedRepo> = inputs
        .workspace_repositories
        .iter()
        .filter(|repo| !inputs.parked.contains(&repo.id))
        .filter(|repo| grant.is_none_or(|grant| grant.contains(&repo.id)))
        .collect();
    let inherited = dedup(&inputs.history_exposed);
    let governed = governed_repositories(inputs, &remaining, &inherited);
    let remaining_ids: Vec<String> = remaining.iter().map(|repo| repo.id.clone()).collect();

    match resolve_effective_repo_llm_policy(&governed, &inputs.routing, &inputs.configured_accounts)
    {
        Ok(policy) => {
            let associated_account = bind_account(&policy, inputs, agent)?;
            Ok(SessionLlmPolicy {
                history_exposed_repositories: governed.iter().map(|r| r.id.clone()).collect(),
                parked_repositories: inputs
                    .workspace_repositories
                    .iter()
                    .filter(|repo| !remaining_ids.contains(&repo.id))
                    .map(|repo| repo.id.clone())
                    .collect(),
                remaining_repositories: remaining_ids,
                manifest_only_triage: false,
                policy,
                associated_account,
            })
        }
        Err(error)
            if inputs.role == SessionRole::Manager
                && inputs.manager_policy.triage_mode == Some(TriageMode::ManifestOnly)
                && !matches!(
                    error.kind,
                    DisjointRepoPolicyKind::InvalidRoutingRule { .. }
                ) =>
        {
            manifest_only_triage(inputs, &inherited, agent)
        }
        Err(error) => Err(ContractError::DisjointRepositoryLlmPolicy(error)),
    }
}

/// `RAR-AREQ5` case 2: the Manager triages a disjoint workspace from its
/// manifest. Every member is parked, so no member code is governed; the
/// Manager's own account comes from `[manager_agent.llm-policy]`, else the
/// workspace root repository's policy, and must still satisfy any inherited
/// history.
fn manifest_only_triage(
    inputs: &RepoLlmPolicyInputs,
    inherited: &[String],
    agent: Option<&str>,
) -> Result<SessionLlmPolicy, ContractError> {
    let manager = &inputs.manager_policy;
    let manager_restricts =
        manager.allowed_providers.is_some() || manager.allowed_accounts.is_some();
    let mut permitted: Vec<ConfiguredAccount> = if manager_restricts {
        inputs
            .configured_accounts
            .iter()
            .filter(|account| manager_policy_permits(manager, account))
            .cloned()
            .collect()
    } else if let Some(root) = &inputs.workspace_root_repository {
        resolve_effective_repo_llm_policy(
            std::slice::from_ref(root),
            &inputs.routing,
            &inputs.configured_accounts,
        )
        .map_err(ContractError::DisjointRepositoryLlmPolicy)?
        .permitted_accounts
    } else {
        inputs.configured_accounts.clone()
    };

    // Inherited transcript history still governs the Manager.
    let mut history_policy = None;
    if !inherited.is_empty() {
        let history = governed_repositories(inputs, &[], inherited);
        let policy = resolve_effective_repo_llm_policy(
            &history,
            &inputs.routing,
            &inputs.configured_accounts,
        )
        .map_err(ContractError::DisjointRepositoryLlmPolicy)?;
        permitted.retain(|account| policy.permits(account));
        history_policy = Some(policy);
    }
    if permitted.is_empty() {
        return Err(ContractError::ManagerPolicyPermitsNoAccount {
            configured: inputs
                .configured_accounts
                .iter()
                .map(ConfiguredAccount::qualified)
                .collect(),
            history_exposed_repositories: inherited.to_vec(),
        });
    }

    let mut providers: Vec<String> = match &manager.allowed_providers {
        Some(list) => list.iter().map(|p| p.trim().to_ascii_lowercase()).collect(),
        None => UpstreamLlmProvider::ALL.iter().map(|p| p.id().to_string()).collect(),
    };
    let mut providers_restricted = manager.allowed_providers.is_some();
    let mut repositories = Vec::new();
    let mut preferred_accounts = Vec::new();
    let mut default_unmatched_policy = DefaultUnmatchedPolicy::Allow;
    if let Some(policy) = history_policy {
        providers.retain(|p| policy.allowed_providers.contains(p));
        providers_restricted |= policy.providers_restricted;
        repositories = policy.repositories;
        preferred_accounts = policy.preferred_accounts;
        default_unmatched_policy = policy.default_unmatched_policy;
    }
    let mut allowed_accounts: Vec<String> = Vec::new();
    for account in &permitted {
        if !allowed_accounts.contains(&account.name) {
            allowed_accounts.push(account.name.clone());
        }
    }
    let policy = EffectiveRepoLlmPolicy {
        governed_repositories: inherited.to_vec(),
        allowed_providers: providers,
        providers_restricted,
        allowed_accounts,
        permitted_accounts: permitted,
        preferred_accounts,
        default_unmatched_policy,
        ignored_routing_scopes: Vec::new(),
        repositories,
    };
    let associated_account = bind_account(&policy, inputs, agent)?;
    Ok(SessionLlmPolicy {
        remaining_repositories: Vec::new(),
        history_exposed_repositories: inherited.to_vec(),
        parked_repositories: inputs.workspace_repositories.iter().map(|r| r.id.clone()).collect(),
        manifest_only_triage: true,
        policy,
        associated_account,
    })
}

/// The account a session binds: the requested one when permitted, else the
/// first permitted account of `agent` (ranked: `preferred-accounts` first),
/// else the first permitted account.
fn bind_account(
    policy: &EffectiveRepoLlmPolicy,
    inputs: &RepoLlmPolicyInputs,
    agent: Option<&str>,
) -> Result<Option<String>, ContractError> {
    let not_permitted = |account: String| ContractError::AccountNotPermitted {
        account,
        permitted: policy.permitted_accounts.iter().map(ConfiguredAccount::qualified).collect(),
        governed_repositories: policy.governed_repositories.clone(),
    };
    if let Some(requested) = &inputs.requested_account {
        let matched = policy
            .permitted_accounts
            .iter()
            .find(|account| {
                account.matches_token(requested) && agent.is_none_or(|agent| account.agent == agent)
            })
            .ok_or_else(|| not_permitted(requested.clone()))?;
        return Ok(Some(matched.name.clone()));
    }
    match agent {
        Some(agent) => policy
            .permitted_for_agent(agent)
            .next()
            .map(|account| Some(account.name.clone()))
            .ok_or_else(|| not_permitted(format!("{agent}:*"))),
        None => Ok(policy.permitted_accounts.first().map(|account| account.name.clone())),
    }
}

/// Why restoring `repository` into the session in place would also be unsafe:
/// the policy of the expanded governed set, judged against the session's bound
/// account. `None` when the expansion would be policy-compatible (it is still
/// refused: expansion is a new preparation).
pub(crate) fn expansion_conflict(
    inputs: &RepoLlmPolicyInputs,
    governed: &[String],
    repository: &str,
    associated_account: Option<&str>,
) -> Option<ContractError> {
    let mut ids = governed.to_vec();
    if !ids.iter().any(|id| id == repository) {
        ids.push(repository.to_string());
    }
    let expanded = governed_repositories(inputs, &[], &ids);
    match resolve_effective_repo_llm_policy(&expanded, &inputs.routing, &inputs.configured_accounts)
    {
        Err(error) => Some(ContractError::DisjointRepositoryLlmPolicy(error)),
        Ok(policy) => {
            associated_account
                .filter(|account| !policy.permits_token(account))
                .map(|account| ContractError::AccountNotPermitted {
                    account: account.to_string(),
                    permitted: policy
                        .permitted_accounts
                        .iter()
                        .map(ConfiguredAccount::qualified)
                        .collect(),
                    governed_repositories: policy.governed_repositories,
                })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn t_parking_moves_members_and_refuses_unsafe_ids() {
        let root = tempfile::tempdir().expect("tempdir");
        for id in ["a", "b"] {
            std::fs::create_dir_all(root.path().join(id).join(".git")).expect("mkdir");
        }
        assert!(parked_repositories(root.path()).expect("read").is_empty());
        park_repositories(root.path(), &["a"]).expect("park a");
        assert!(!root.path().join("a").exists());
        assert!(parking_dir(root.path()).join("a").join(".git").exists());
        assert_eq!(
            parked_repositories(root.path()).expect("read"),
            BTreeSet::from(["a".to_string()])
        );
        // Parking an already-parked member is a no-op; a missing one is an error.
        park_repositories(root.path(), &["a"]).expect("idempotent");
        assert_eq!(
            park_repositories(root.path(), &["missing"]).expect_err("missing").kind(),
            io::ErrorKind::NotFound
        );
        for bad in ["", "..", "x/y", PARKING_DIR] {
            assert_eq!(
                park_repositories(root.path(), &[bad]).expect_err(bad).kind(),
                io::ErrorKind::InvalidInput,
                "{bad:?}"
            );
        }
        assert!(root.path().join("b").exists(), "b was never asked to park");
        // A member whose membership path is nested and differs from its id is
        // parked under its id; a path leaving the root is refused.
        std::fs::create_dir_all(root.path().join("libs/shared/.git")).expect("mkdir");
        park_repository_at(root.path(), "shared", Path::new("libs/shared")).expect("park");
        assert!(!root.path().join("libs/shared").exists());
        assert!(parking_dir(root.path()).join("shared").join(".git").exists());
        for bad in ["../b", "/b", ""] {
            assert_eq!(
                park_repository_at(root.path(), "b", Path::new(bad)).expect_err(bad).kind(),
                io::ErrorKind::InvalidInput,
                "{bad:?}"
            );
        }
    }
}
