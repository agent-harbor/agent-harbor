// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Resolving one launch's execution contract.
//!
//! A launch is resolved once, through the same merge as configuration:
//!
//! 1. the profile's layers (or one published revision),
//! 2. the binding's `execution-overrides`, if a binding launched it,
//! 3. the launch's explicit overrides,
//! 4. the launch's inline fields (its anonymous profile).
//!
//! Steps 1–3 merge under the field rules, so a grant is intersected at every
//! step and can never be widened. Inline fields fill only fields steps 1–3 left
//! unset: a field set both inline and by the profile without an explicit
//! override is an `ambiguous-field` diagnostic naming both origins, never a
//! silent precedence decision (`specs/Execution-Profiles.md` § "Compatibility
//! and implementation"). A field set inline that an explicit override also sets
//! yields to the override.
//!
//! When the launch carries repository LLM policy inputs
//! ([`LaunchSettings::repo_llm_policy`]), the contract also records the
//! session's repository view and LLM governance (RAR3): its remaining and
//! history-exposed repositories, the effective allowed providers and accounts
//! over $\text{GovernedRepos}(S)$, and the bound `associated_account`. A
//! disjoint policy is [`ContractError::DisjointRepositoryLlmPolicy`] and an
//! error diagnostic, so admission ([`ResolvedExecutionContract::launch_request`])
//! and the preview refuse the launch.

use std::collections::BTreeMap;

use ah_config_types::execution_profiles::{ExecutionBindingBody, ExecutionProfileBody};
use ah_credentials::config::{
    DISJOINT_REPOSITORY_LLM_POLICY_CODE, DisjointRepoPolicyError, EffectiveRepoLlmPolicy,
};
use ah_rest_api_contract::{
    ContractLlmPolicy, CreateTaskRequest, DiagnosticCode, FieldDiagnostic, FieldOrigin,
};
use serde::Serialize;
use serde_json::Value;

use crate::catalog::ResolvedProfile;
use crate::merge::{Contribution, Merged, MergedField};
use crate::normalize::{AnonymousProfile, TaskLaunchInput, launch_request};
use crate::rules::is_one_inline_field;
use crate::session_policy::{RepoLlmPolicyInputs, expansion_conflict, resolve_session_llm_policy};
use crate::validate::{validate_contribution, validate_merged};

/// Everything one launch names.
#[derive(Clone, Debug, Default)]
pub struct LaunchSettings {
    /// The selected profile, merged from its layers or read from a published
    /// revision.
    pub profile: Option<ResolvedProfile>,
    /// The binding that launched it: its name and execution keys.
    pub binding: Option<(String, ExecutionBindingBody)>,
    /// Explicit per-launch overrides.
    pub overrides: Option<ExecutionProfileBody>,
    /// The launch's inline fields.
    pub inline: Option<AnonymousProfile>,
    /// The session's workspace repositories, parking, inherited history and
    /// credential accounts, when the launch's repository LLM policy is
    /// resolved with the contract (RAR3). `None`: the contract makes no LLM
    /// policy decision (a pure profile preview without a workspace).
    pub repo_llm_policy: Option<RepoLlmPolicyInputs>,
}

/// Why a contract cannot be admitted under repository LLM policy.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, thiserror::Error)]
#[serde(tag = "code", rename_all = "kebab-case")]
pub enum ContractError {
    /// The governed repositories permit no common provider or configured
    /// account (`disjoint-repository-llm-policy`), naming every restricting
    /// repository and the scope or rule that restricted it.
    #[error("{0}")]
    DisjointRepositoryLlmPolicy(DisjointRepoPolicyError),
    /// The requested (or bound) account is outside the governed repositories'
    /// permitted accounts.
    #[error(
        "{DISJOINT_REPOSITORY_LLM_POLICY_CODE}: account {account} is not permitted by the \
         governed repositories [{}]; permitted accounts: [{}]",
        governed_repositories.join(", "),
        permitted.join(", ")
    )]
    AccountNotPermitted {
        /// The account token.
        account: String,
        /// The permitted accounts (`agent:label`), preferred first.
        permitted: Vec<String>,
        /// The governed repositories.
        governed_repositories: Vec<String>,
    },
    /// A Manager in manifest-only triage: `[manager_agent.llm-policy]` (and any
    /// inherited history) permits none of the configured accounts.
    #[error(
        "{DISJOINT_REPOSITORY_LLM_POLICY_CODE}: [manager_agent.llm-policy] permits none of the \
         configured accounts [{}] for manifest-only triage{}",
        configured.join(", "),
        if history_exposed_repositories.is_empty() {
            String::new()
        } else {
            format!(" (history exposes {})", history_exposed_repositories.join(", "))
        }
    )]
    ManagerPolicyPermitsNoAccount {
        /// The configured accounts (`agent:label`).
        configured: Vec<String>,
        /// The inherited history-exposed repositories.
        history_exposed_repositories: Vec<String>,
    },
    /// A parked repository cannot be restored into an active session in
    /// place: expanding the repository selection is a new workspace
    /// preparation with a new recorded contract
    /// (`specs/Workspace-Repositories.md` §"Full workspace starting points and
    /// session views").
    #[error(
        "repository {repository} is parked in this session and cannot be restored in place: \
         expanding the repository selection requires a new workspace preparation with a new \
         recorded contract{}",
        conflict.as_ref().map(|c| format!("; the expanded selection would also be refused: {c}")).unwrap_or_default()
    )]
    ParkedRepositoryRestoreRejected {
        /// The parked repository.
        repository: String,
        /// The session's bound account.
        associated_account: Option<String>,
        /// Why the expanded selection would also fail repository LLM policy
        /// for this session (its policy is disjoint, or excludes the bound
        /// account), when it would.
        conflict: Option<Box<ContractError>>,
    },
}

impl ContractError {
    /// The stable wire code.
    pub fn code(&self) -> &'static str {
        match self {
            Self::DisjointRepositoryLlmPolicy(_)
            | Self::AccountNotPermitted { .. }
            | Self::ManagerPolicyPermitsNoAccount { .. } => DISJOINT_REPOSITORY_LLM_POLICY_CODE,
            Self::ParkedRepositoryRestoreRejected { .. } => "parked-repository-restore-rejected",
        }
    }
}

/// A launch's resolved execution contract: every resolved field with its
/// origins, and the diagnostics of the resolution.
#[derive(Clone, Debug)]
pub struct ResolvedExecutionContract {
    /// The profile it was resolved from, if one was named.
    pub profile: Option<String>,
    /// The published revision it was resolved from, if it was pinned.
    pub profile_revision: Option<String>,
    merged: Merged,
    /// Field-level diagnostics.
    pub diagnostics: Vec<FieldDiagnostic>,
    /// $\text{RemainingRepos}(S)$: the workspace repositories visible in the
    /// session's view (not parked, inside the `repositories` grant). Empty
    /// when no repository LLM policy was resolved, and for a Manager in
    /// manifest-only triage.
    pub remaining_repositories: Vec<String>,
    /// The session's cumulative history exposure: the inherited
    /// $\text{HistoryExposedRepos}(S)$ plus the remaining repositories, i.e.
    /// $\text{GovernedRepos}(S)$. A fork or resume of this session inherits it.
    pub history_exposed_repositories: Vec<String>,
    /// The members the session's preparation parks in
    /// `<session-root>/.ah-parked/<repo-id>`.
    pub parked_repositories: Vec<String>,
    /// Whether this is a Manager triaging from the manifest only.
    pub manifest_only_triage: bool,
    /// The effective providers over the governed repositories, when resolved.
    pub allowed_providers: Option<Vec<String>>,
    /// The permitted account labels, preferred first, when resolved.
    pub allowed_accounts: Option<Vec<String>>,
    /// The account the session is bound to, when resolved.
    pub associated_account: Option<String>,
    /// The full effective policy with per-repository provenance.
    pub repo_llm_policy: Option<EffectiveRepoLlmPolicy>,
    /// Why the repository LLM policy refused the launch, when it did.
    pub llm_policy_error: Option<ContractError>,
    /// The policy inputs the contract was resolved with, kept so a later
    /// expansion request can be judged against the same configuration.
    llm_policy_inputs: Option<RepoLlmPolicyInputs>,
}

impl ResolvedExecutionContract {
    /// The resolved fields.
    pub fn merged(&self) -> &Merged {
        &self.merged
    }

    /// The resolved fields as a profile. Fields that failed validation were
    /// dropped (and reported), so this always parses.
    pub fn body(&self) -> ExecutionProfileBody {
        serde_json::from_value(Value::Object(self.merged.table())).unwrap_or_default()
    }

    /// The origins of every resolved field.
    pub fn origins(&self) -> BTreeMap<String, Vec<FieldOrigin>> {
        self.merged.origins()
    }

    /// Whether no diagnostic blocks the launch.
    pub fn is_launchable(&self) -> bool {
        !self.diagnostics.iter().any(FieldDiagnostic::is_error)
    }

    /// The `CreateTaskRequest` this contract launches with `input`.
    pub fn launch_request(
        &self,
        input: &TaskLaunchInput,
    ) -> Result<CreateTaskRequest, Vec<FieldDiagnostic>> {
        if !self.is_launchable() {
            return Err(self.diagnostics.iter().filter(|d| d.is_error()).cloned().collect());
        }
        launch_request(&self.body(), input)
    }
}

fn validated(
    origin: FieldOrigin,
    body: &ExecutionProfileBody,
    out: &mut Vec<FieldDiagnostic>,
) -> Contribution {
    let raw = Contribution::from_body(origin, body);
    let (table, mut diagnostics) = validate_contribution(&raw.table, &raw.origin);
    out.append(&mut diagnostics);
    Contribution {
        origin: raw.origin,
        table,
    }
}

/// Resolve a launch.
pub fn resolve_contract(settings: &LaunchSettings) -> ResolvedExecutionContract {
    let mut diagnostics = Vec::new();
    let mut merged = Merged::default();
    let mut profile_name = None;
    if let Some(profile) = &settings.profile {
        profile_name = Some(profile.name.clone());
        merged = profile.merged.clone();
        diagnostics.extend(profile.diagnostics.iter().cloned());
    }

    if let Some((name, binding)) = &settings.binding {
        if let Some(overrides) = &binding.execution_overrides {
            let contribution = validated(
                FieldOrigin::Binding {
                    binding: name.clone(),
                },
                overrides,
                &mut diagnostics,
            );
            merged.apply(&contribution);
        }
    }

    let mut overridden = Vec::new();
    if let Some(overrides) = &settings.overrides {
        let contribution = validated(FieldOrigin::Override, overrides, &mut diagnostics);
        overridden = crate::rules::flatten(&contribution.table)
            .into_iter()
            .map(|(path, _)| path)
            .collect();
        merged.apply(&contribution);
    }

    if let Some(inline) = &settings.inline {
        for contribution in inline.contributions() {
            let (table, mut found) =
                validate_contribution(&contribution.table, &contribution.origin);
            diagnostics.append(&mut found);
            for (path, value) in crate::rules::flatten(&table) {
                if overridden.iter().any(|set| is_one_inline_field(set, &path)) {
                    diagnostics.push(FieldDiagnostic::warning(
                        path.clone(),
                        DiagnosticCode::AmbiguousField,
                        "set inline and by an explicit override; the override applies",
                        vec![contribution.origin.clone(), FieldOrigin::Override],
                    ));
                    continue;
                }
                let existing = merged.fields().iter().find(|(set, field)| {
                    is_one_inline_field(set, &path)
                        && !matches!(field.origins[..], [FieldOrigin::Inline { .. }])
                });
                match existing.map(|(_, field)| field) {
                    Some(existing) => {
                        let mut origins = existing.origins.clone();
                        origins.push(contribution.origin.clone());
                        diagnostics.push(FieldDiagnostic::error(
                            path.clone(),
                            DiagnosticCode::AmbiguousField,
                            "set both inline and by the execution profile; name it in the \
                             launch's explicit overrides to override the profile, or leave one \
                             of them unset",
                            origins,
                        ));
                    }
                    None => merged.set(
                        &path,
                        MergedField {
                            value,
                            origins: vec![contribution.origin.clone()],
                        },
                    ),
                }
            }
        }
    }

    diagnostics.append(&mut merged.take_diagnostics());
    diagnostics.extend(validate_merged(&merged));
    let mut contract = ResolvedExecutionContract {
        profile: profile_name,
        profile_revision: None,
        merged,
        diagnostics,
        remaining_repositories: Vec::new(),
        history_exposed_repositories: Vec::new(),
        parked_repositories: Vec::new(),
        manifest_only_triage: false,
        allowed_providers: None,
        allowed_accounts: None,
        associated_account: None,
        repo_llm_policy: None,
        llm_policy_error: None,
        llm_policy_inputs: None,
    };
    if let Some(inputs) = &settings.repo_llm_policy {
        contract.apply_repo_llm_policy(inputs);
    }
    contract
}

/// The agent software a profile body names, without its `@version`: the
/// `agent` shorthand, or the only entry of `agents`. `None` for a
/// multi-agent launch, which binds per agent at launch.
pub fn single_agent(body: &ExecutionProfileBody) -> Option<String> {
    let spelled = match (&body.agent, &body.agents) {
        (Some(agent), _) => agent.clone(),
        (None, Some(agents)) if agents.len() == 1 => agents[0].agent.software.cli_arg().to_string(),
        _ => return None,
    };
    let name = spelled.split('@').next().unwrap_or_default().trim();
    (!name.is_empty()).then(|| name.to_ascii_lowercase())
}

impl ResolvedExecutionContract {
    /// Mark the contract as resolved from a published revision.
    pub fn pinned_to(mut self, revision: impl Into<String>) -> Self {
        self.profile_revision = Some(revision.into());
        self
    }

    /// Add a diagnostic found after resolution (an unknown workspace, a
    /// closure outside the grant).
    pub fn push_diagnostic(&mut self, diagnostic: FieldDiagnostic) {
        self.diagnostics.push(diagnostic);
    }

    /// A contract assembled from already-merged fields (a child narrowed from
    /// its parent's sealed contract, [`crate::admission::child_contract`]).
    ///
    /// It makes no repository LLM policy decision of its own; a child carries
    /// its parent's forward with [`Self::with_inherited_llm_policy`].
    pub fn from_parts(
        profile: Option<String>,
        profile_revision: Option<String>,
        merged: Merged,
        diagnostics: Vec<FieldDiagnostic>,
    ) -> Self {
        let mut diagnostics = diagnostics;
        diagnostics.extend(validate_merged(&merged));
        Self {
            profile,
            profile_revision,
            merged,
            diagnostics,
            remaining_repositories: Vec::new(),
            history_exposed_repositories: Vec::new(),
            parked_repositories: Vec::new(),
            manifest_only_triage: false,
            allowed_providers: None,
            allowed_accounts: None,
            associated_account: None,
            repo_llm_policy: None,
            llm_policy_error: None,
            llm_policy_inputs: None,
        }
    }

    /// Carry a sealed parent contract's repository LLM policy into a child
    /// narrowed from it: the child's history includes its parent's, so it
    /// keeps the parent's governed repositories, permitted providers and
    /// accounts and its bound account. The child never widens them, and the
    /// sealed child records the same policy (`ExecutionContract::llm_policy`).
    pub fn with_inherited_llm_policy(mut self, policy: Option<&ContractLlmPolicy>) -> Self {
        if let Some(policy) = policy {
            self.history_exposed_repositories = policy.governed_repositories.clone();
            self.allowed_providers = Some(policy.allowed_providers.clone());
            self.allowed_accounts = Some(policy.allowed_accounts.clone());
            self.associated_account = policy.associated_account.clone();
        }
        self
    }

    /// The repository LLM policy a sealed contract records: present when the
    /// contract resolved one (or inherited one from its parent), with the
    /// governed repositories sorted.
    pub fn sealed_llm_policy(&self) -> Option<ContractLlmPolicy> {
        let allowed_accounts = self.allowed_accounts.clone()?;
        let mut governed_repositories = self.history_exposed_repositories.clone();
        governed_repositories.sort();
        governed_repositories.dedup();
        Some(ContractLlmPolicy {
            governed_repositories,
            allowed_providers: self.allowed_providers.clone().unwrap_or_default(),
            allowed_accounts,
            associated_account: self.associated_account.clone(),
        })
    }

    /// Resolve the session's repository LLM policy over its governed
    /// repositories and record it (or the refusal) on the contract.
    ///
    /// Public because the server applies it *later* than a client does. A
    /// client knows the inputs before it resolves the contract and passes them
    /// as [`LaunchSettings::repo_llm_policy`]; the server derives them from the
    /// dependency closure, and the closure is planned from the contract body's
    /// `projects`, so at resolution time they cannot exist yet. It calls this
    /// once the closure is planned and before `seal`, which is where a
    /// disjoint policy becomes a refusal either way.
    pub fn apply_repo_llm_policy(&mut self, inputs: &RepoLlmPolicyInputs) {
        let body = self.body();
        let agent = single_agent(&body);
        self.llm_policy_inputs = Some(inputs.clone());
        match resolve_session_llm_policy(inputs, body.repositories.as_deref(), agent.as_deref()) {
            Ok(resolved) => {
                self.remaining_repositories = resolved.remaining_repositories;
                self.history_exposed_repositories = resolved.history_exposed_repositories;
                self.parked_repositories = resolved.parked_repositories;
                self.manifest_only_triage = resolved.manifest_only_triage;
                self.allowed_providers = Some(resolved.policy.allowed_providers.clone());
                self.allowed_accounts = Some(resolved.policy.allowed_accounts.clone());
                self.associated_account = resolved.associated_account;
                self.repo_llm_policy = Some(resolved.policy);
            }
            Err(error) => {
                let origins = self.origins().remove("repositories").unwrap_or_default();
                self.diagnostics.push(FieldDiagnostic::error(
                    "repositories",
                    DiagnosticCode::DisjointRepositoryLlmPolicy,
                    error.to_string(),
                    origins,
                ));
                self.llm_policy_error = Some(error);
            }
        }
    }

    /// Restore a parked repository into this (active) session's view in place.
    ///
    /// Always refused for a repository outside
    /// [`Self::remaining_repositories`]: an agent cannot restore a parked
    /// repository, and expanding a session's repository selection is a new
    /// workspace preparation with a new recorded contract. The refusal also
    /// says whether that new selection would itself be refused for this
    /// session's transcript — its policy over the expanded
    /// $\text{GovernedRepos}(S)$ is disjoint, or excludes the bound
    /// `associated_account` — in which case the expansion needs a fresh session
    /// without inherited history. A repository already remaining is a no-op.
    pub fn restore_parked_repository_in_place(
        &self,
        repository: &str,
    ) -> Result<(), ContractError> {
        if self.remaining_repositories.iter().any(|id| id == repository) {
            return Ok(());
        }
        let conflict = self.llm_policy_inputs.as_ref().and_then(|inputs| {
            expansion_conflict(
                inputs,
                &self.history_exposed_repositories,
                repository,
                self.associated_account.as_deref(),
            )
        });
        Err(ContractError::ParkedRepositoryRestoreRejected {
            repository: repository.to_string(),
            associated_account: self.associated_account.clone(),
            conflict: conflict.map(Box::new),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session_policy::{SessionRole, park_repositories, parked_repositories};
    use ah_config_types::policy_floor::{ConfigScopeTier, ScopeRef};
    use ah_credentials::config::{
        ConfiguredAccount, DisjointRepoPolicyKind, GovernedRepo, ManagerLlmPolicyConfig,
        RepoLlmPolicyConfig, TriageMode, UpstreamLlmProvider,
    };
    use ah_credentials::test_utils::TestLog;

    const MEMBERS: [&str; 3] = ["repo-personal", "repo-company-a", "repo-shared-oss"];

    fn strings(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    /// The workspace manifest's per-repository `[repositories.<id>.llm-policy]`
    /// entries, read at the trusted workspace-file scope.
    fn member(id: &str, allowed_accounts: Option<&[&str]>) -> GovernedRepo {
        let repo = GovernedRepo::new(id)
            .with_remote(format!("https://github.com/example/{id}.git"))
            .with_path(format!("/workspace/{id}"));
        match allowed_accounts {
            None => repo,
            Some(accounts) => repo.with_layer(
                ScopeRef::new("workspace-file", ConfigScopeTier::Configured),
                RepoLlmPolicyConfig {
                    allowed_accounts: Some(strings(accounts)),
                    ..RepoLlmPolicyConfig::default()
                },
            ),
        }
    }

    /// A freshly prepared session instance: every member's working tree at
    /// `<session-root>/<repo-id>`, nothing parked yet.
    fn prepare_session_root() -> tempfile::TempDir {
        let root = tempfile::tempdir().expect("session root");
        for id in MEMBERS {
            std::fs::create_dir_all(root.path().join(id).join(".git")).expect("member worktree");
        }
        root
    }

    fn inputs(role: SessionRole, session_root: &std::path::Path) -> RepoLlmPolicyInputs {
        RepoLlmPolicyInputs {
            workspace_repositories: vec![
                member("repo-personal", Some(&["personal-claude"])),
                member("repo-company-a", Some(&["company-a-claude"])),
                member("repo-shared-oss", None),
            ],
            role,
            manager_policy: ManagerLlmPolicyConfig {
                triage_mode: Some(TriageMode::ManifestOnly),
                allowed_providers: Some(strings(&["anthropic"])),
                allowed_accounts: Some(strings(&["company-a-claude"])),
            },
            configured_accounts: vec![
                ConfiguredAccount::new(
                    "claude",
                    "personal-claude",
                    Some(UpstreamLlmProvider::Anthropic),
                ),
                ConfiguredAccount::new(
                    "claude",
                    "company-a-claude",
                    Some(UpstreamLlmProvider::Anthropic),
                ),
            ],
            ..RepoLlmPolicyInputs::default()
        }
        .with_session_root(session_root)
        .expect("parking directory reads")
    }

    /// A Claude launch: the contract binds the agent's highest-ranked
    /// permitted account.
    fn launch(inputs: RepoLlmPolicyInputs) -> ResolvedExecutionContract {
        resolve_contract(&LaunchSettings {
            overrides: Some(
                serde_json::from_value(serde_json::json!({
                    "agents": [{
                        "agent": { "software": "claude", "version": "latest" },
                        "model": "sonnet"
                    }]
                }))
                .expect("a one-agent profile"),
            ),
            repo_llm_policy: Some(inputs),
            ..LaunchSettings::default()
        })
    }

    fn task_input() -> TaskLaunchInput {
        TaskLaunchInput {
            prompt: "implement the change".to_string(),
            org_id: None,
            project_id: None,
            labels: Default::default(),
            origin: None,
            webhooks: Vec::new(),
            output: Default::default(),
            statistics: None,
            llm_provider: None,
            context_files: None,
            task_context_files: None,
            with_desktop: None,
            allow_desktop_sharing: false,
            parent_session_id: None,
            priority: None,
            origin_front_end: None,
            sub_session_supervisor: None,
            execution_profile: None,
            allowed_tools: None,
            sandbox_ro_paths: Vec::new(),
            completion_criteria: None,
        }
    }

    /// RAR3: a Manager-reduced implementation session derives its account from
    /// GovernedRepos(S) = RemainingRepos(S) ∪ HistoryExposedRepos(S), where the
    /// remaining repositories exclude the ones parked in `.ah-parked/`.
    #[test]
    fn test_manager_workspace_reduction_and_manifest_triage_unblock_implementation_session() {
        let log = TestLog::new(
            "test_manager_workspace_reduction_and_manifest_triage_unblock_implementation_session",
        );

        // (1) An unrestricted code-reading session on the full workspace fails
        // closed: repo-personal and repo-company-a permit disjoint accounts.
        let full = prepare_session_root();
        let refused = launch(inputs(SessionRole::Implementation, full.path()));
        log.append(format!(
            "full-workspace contract: {:?}",
            refused.llm_policy_error
        ));
        match &refused.llm_policy_error {
            Some(ContractError::DisjointRepositoryLlmPolicy(error)) => {
                assert_eq!(error.kind, DisjointRepoPolicyKind::NoPermittedAccount);
                assert_eq!(
                    error.restricting_repositories(),
                    vec!["repo-personal", "repo-company-a"]
                );
            }
            other => panic!("expected DisjointRepositoryLlmPolicy, got {other:?}"),
        }
        assert_eq!(refused.associated_account, None);
        assert_eq!(refused.allowed_accounts, None);
        // Admission refuses it with the wire code.
        assert!(!refused.is_launchable());
        let admission = refused
            .launch_request(&task_input())
            .expect_err("admission refuses a disjoint governed set");
        assert_eq!(admission.len(), 1, "{admission:?}");
        assert_eq!(
            admission[0].code,
            DiagnosticCode::DisjointRepositoryLlmPolicy
        );
        assert_eq!(admission[0].field, "repositories");
        assert!(admission[0].message.contains("disjoint-repository-llm-policy"));
        assert!(admission[0].message.contains("repo-personal"));
        assert!(admission[0].message.contains("repo-company-a"));
        // The one admission path (WA5) seals nothing for it either: `seal`
        // refuses every error diagnostic of the resolution, so the policy
        // refusal reaches the server's admission without a second check.
        let sealed = crate::admission::seal(
            &refused,
            &crate::admission::SealInputs {
                policy_revision: crate::admission::policy_revision([]),
                ..crate::admission::SealInputs::default()
            },
        )
        .expect_err("WA5 admission refuses a disjoint governed set");
        assert!(
            sealed.iter().any(|d| d.code == DiagnosticCode::DisjointRepositoryLlmPolicy
                && d.field == "repositories"),
            "{sealed:?}"
        );

        // (2) The Manager on the same unreduced workspace triages from the
        // manifest only under [manager_agent.llm-policy]: no member is
        // remaining, every member is parked, and nothing is governed.
        let triage_root = prepare_session_root();
        let manager = launch(inputs(SessionRole::Manager, triage_root.path()));
        log.append(format!(
            "manager contract: remaining={:?} parked={:?} account={:?}",
            manager.remaining_repositories, manager.parked_repositories, manager.associated_account
        ));
        assert!(manager.is_launchable(), "{:?}", manager.diagnostics);
        assert!(manager.manifest_only_triage);
        assert!(manager.remaining_repositories.is_empty());
        assert!(manager.history_exposed_repositories.is_empty());
        assert_eq!(manager.parked_repositories, strings(&MEMBERS));
        assert_eq!(manager.allowed_providers, Some(strings(&["anthropic"])));
        assert_eq!(
            manager.allowed_accounts,
            Some(strings(&["company-a-claude"]))
        );
        assert_eq!(
            manager.associated_account.as_deref(),
            Some("company-a-claude")
        );
        // Preparing the Manager's session per its contract leaves no member
        // working tree mounted at its path.
        park_repositories(triage_root.path(), &manager.parked_repositories).expect("park");
        for id in MEMBERS {
            assert!(!triage_root.path().join(id).exists(), "{id} is mounted");
        }
        assert_eq!(
            parked_repositories(triage_root.path()).expect("read"),
            MEMBERS.iter().map(|s| s.to_string()).collect()
        );
        // Without manifest-only triage the Manager is governed like any session.
        let mut intersection = inputs(SessionRole::Manager, full.path());
        intersection.manager_policy.triage_mode = Some(TriageMode::Intersection);
        assert!(matches!(
            launch(intersection).llm_policy_error,
            Some(ContractError::DisjointRepositoryLlmPolicy(_))
        ));

        // (3) The Manager reduces the workspace for a clean-history
        // implementation session: a new preparation parks repo-personal.
        let implementation_root = prepare_session_root();
        park_repositories(implementation_root.path(), &["repo-personal"]).expect("park");
        let implementation = launch(inputs(
            SessionRole::Implementation,
            implementation_root.path(),
        ));
        log.append(format!(
            "implementation contract: remaining={:?} history={:?} accounts={:?} account={:?} error={:?}",
            implementation.remaining_repositories,
            implementation.history_exposed_repositories,
            implementation.allowed_accounts,
            implementation.associated_account,
            implementation.llm_policy_error,
        ));
        assert!(
            implementation.is_launchable(),
            "{:?}",
            implementation.diagnostics
        );
        assert_eq!(implementation.llm_policy_error, None);
        assert_eq!(
            implementation.remaining_repositories,
            strings(&["repo-company-a", "repo-shared-oss"])
        );
        assert_eq!(
            implementation.history_exposed_repositories,
            strings(&["repo-company-a", "repo-shared-oss"])
        );
        assert_eq!(
            implementation.parked_repositories,
            strings(&["repo-personal"])
        );
        assert!(!implementation.manifest_only_triage);
        assert_eq!(
            implementation.allowed_accounts,
            Some(strings(&["company-a-claude"]))
        );
        assert_eq!(
            implementation.associated_account,
            Some("company-a-claude".to_string())
        );
        let policy = implementation.repo_llm_policy.as_ref().expect("policy recorded");
        assert_eq!(
            policy.governed_repositories,
            strings(&["repo-company-a", "repo-shared-oss"])
        );
        let request = implementation
            .launch_request(&task_input())
            .expect("admission accepts the reduced session");
        assert_eq!(request.prompt, "implement the change");

        // WA5 admission seals the policy into the persisted contract, and a
        // child narrowed from that contract carries it forward unchanged.
        let sealed = crate::admission::seal(
            &implementation,
            &crate::admission::SealInputs {
                policy_revision: crate::admission::policy_revision([]),
                ..crate::admission::SealInputs::default()
            },
        )
        .expect("WA5 admission seals the reduced session");
        let expected = ContractLlmPolicy {
            governed_repositories: strings(&["repo-company-a", "repo-shared-oss"]),
            allowed_providers: implementation.allowed_providers.clone().expect("providers"),
            allowed_accounts: strings(&["company-a-claude"]),
            associated_account: Some("company-a-claude".to_string()),
        };
        assert_eq!(sealed.contract.llm_policy.as_ref(), Some(&expected));
        assert!(
            sealed.canonical_json.contains("\"associatedAccount\":\"company-a-claude\""),
            "{}",
            sealed.canonical_json
        );
        let child = crate::admission::child_contract(
            &sealed.contract,
            crate::narrow::ParentUsage::default(),
            &ExecutionProfileBody::default(),
            |path| FieldOrigin::Inline {
                field: path.to_string(),
            },
        )
        .expect("an empty child narrows nothing");
        assert_eq!(child.sealed_llm_policy(), Some(expected));
        // Negative control: a contract resolved without policy inputs seals none.
        let unresolved = resolve_contract(&LaunchSettings::default());
        assert_eq!(unresolved.sealed_llm_policy(), None);

        // Negative control: restoring parked repo-personal in place is refused —
        // expansion is a new preparation — and its policy is disjoint from the
        // session's bound company-a-claude.
        let restore = implementation
            .restore_parked_repository_in_place("repo-personal")
            .expect_err("restoring a parked repository in place is refused");
        log.append(format!("restore refusal: {restore}"));
        assert_eq!(restore.code(), "parked-repository-restore-rejected");
        match &restore {
            ContractError::ParkedRepositoryRestoreRejected {
                repository,
                associated_account,
                conflict,
            } => {
                assert_eq!(repository, "repo-personal");
                assert_eq!(associated_account.as_deref(), Some("company-a-claude"));
                match conflict.as_deref() {
                    Some(ContractError::DisjointRepositoryLlmPolicy(error)) => {
                        assert_eq!(
                            error.restricting_repositories(),
                            vec!["repo-company-a", "repo-personal"]
                        );
                    }
                    other => panic!("expected a disjoint-policy conflict, got {other:?}"),
                }
            }
            other => panic!("expected ParkedRepositoryRestoreRejected, got {other:?}"),
        }
        assert!(restore.to_string().contains("requires a new workspace preparation"));
        // Nothing moved: the repository is still parked.
        assert!(!implementation_root.path().join("repo-personal").exists());
        // A repository already in the view is not an expansion.
        assert_eq!(
            implementation.restore_parked_repository_in_place("repo-shared-oss"),
            Ok(())
        );
    }
}
