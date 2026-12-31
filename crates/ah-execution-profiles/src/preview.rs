// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The pure preview (`specs/Execution-Profiles.md` § "API and WebUI").
//!
//! A preview resolves a launch exactly as admission will — the profile's layers
//! or a published revision, explicit overrides, the inline launch — and reports
//! the resolved fields with their origins, the pinned sandbox profile, the
//! dependency closure, the executor requirements and connections the run needs,
//! and field-level diagnostics. It has **no side effects**: it clones nothing,
//! runs no script, releases no token, registers no subscription and creates no
//! task. Its inputs are behind traits so the server and the CLI supply their
//! own (database or local configuration), and the closure comes from the
//! workspace materializer's pure `plan` over a snapshot that was already
//! resolved — never from `resolve`, which fetches.

use std::collections::BTreeSet;

use ah_config_types::sandbox_profiles::{EffectiveConfig, SandboxProfileCatalog};
use ah_project_materializer::protocol::{Plan, ResolvedSource};
use ah_rest_api_contract::{
    ClosureCredential, ClosureRepository, ClosureSource, DiagnosticCode, ExecutionProfilePreview,
    ExecutionProfilePreviewRequest, FieldDiagnostic, FieldOrigin, PinnedSandboxProfile,
    PreviewClosure, PreviewConnections, PreviewExecutorRequirements, PreviewWorkspace,
};
use async_trait::async_trait;
use serde_json::Value;

use crate::catalog::{ExecutionProfileCatalog, ResolvedProfile};
use crate::contract::{LaunchSettings, ResolvedExecutionContract, resolve_contract};
use crate::merge::{Contribution, Merged};
use crate::normalize::{Tenancy, normalize_create_task_request};
use crate::revision::{RevisionDocument, normalize_revision};

/// An enrolled workspace as a preview needs it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkspaceRef {
    /// The `ws_<ULID>` identity.
    pub id: String,
    /// The name within its team.
    pub name: String,
    /// The workspace source, when it is known.
    pub source: Option<WorkspaceSourceRevision>,
    /// The project materializer the workspace names (its enrollment's
    /// `materializer`, `specs/Workspace-Repositories.md` "Tracked branches"):
    /// the id the closure is planned through. `None` is the built-in plain Git
    /// materializer. A planner that has one materializer of its own (a local
    /// preview's `--materializer`) does not read it.
    pub materializer: Option<String>,
}

/// A workspace source revision a closure is planned for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkspaceSourceRevision {
    /// The repository the materializer resolves, as it resolved it (a local
    /// checkout path). `None` when only the revision is known: an enrolled
    /// workspace names its accepted commit, and its closure is planned from a
    /// snapshot whose source resolved to that commit.
    pub repository: Option<String>,
    /// The revision: a ref such as `HEAD` with a repository, a full commit
    /// without one.
    pub revision: String,
    /// The commit `revision` names now, when the caller could read it without
    /// fetching (a local checkout's `HEAD`). A snapshot recorded for the same
    /// repository and ref at another commit is stale: the closure is planned
    /// from a snapshot of this commit, or reported unavailable, never planned
    /// from the stale one.
    pub commit: Option<String>,
}

/// Finds workspaces by identity or name in the caller's scope. Reads only.
#[async_trait]
pub trait WorkspaceDirectory: Send + Sync {
    /// The workspace `name_or_id` names, or why there is none.
    async fn find(&self, name_or_id: &str) -> Result<WorkspaceRef, String>;
}

/// A closure planned from an already-resolved snapshot.
#[derive(Clone, Debug)]
pub struct PlannedClosure {
    /// The materializer.
    pub materializer: String,
    /// The plan.
    pub plan: Plan,
    /// The snapshot's source.
    pub source: ResolvedSource,
    /// How `plan` was isolated.
    pub isolation: String,
}

/// Plans a workspace's dependency closure **without side effects**: from a
/// recorded resolution snapshot, through the materializer's pure `plan`.
#[async_trait]
pub trait ClosurePlanner: Send + Sync {
    /// The closure of `projects` in `workspace`, or why it cannot be planned
    /// without side effects.
    async fn plan(
        &self,
        workspace: &WorkspaceRef,
        projects: &[String],
    ) -> Result<PlannedClosure, String>;
}

/// Reads published revisions. Reads only.
#[async_trait]
pub trait RevisionSource: Send + Sync {
    /// The verified document of `revision`, with the name it was published
    /// from, or `None` when there is no such revision in the caller's scope.
    async fn revision(&self, revision: &str) -> Result<Option<(String, RevisionDocument)>, String>;
}

/// The repository LLM policy inputs (`RAR6`) for a preview, from the closure it
/// just planned and the configuration layer views it resolved in.
///
/// `parked` and `history_exposed` are empty: a preview has no session root to
/// read a parking directory from, and nothing is parked before a launch. The
/// contract's `repositories` grant is applied inside
/// [`crate::contract::ExecutionContract::apply_repo_llm_policy`], not here.
fn preview_repo_llm_policy_inputs(
    config: &ah_config_types::sandbox_profiles::EffectiveConfig,
    closure: &PlannedClosure,
    accounts: &[ah_credentials::routing::ConfiguredAccount],
) -> Result<crate::session_policy::RepoLlmPolicyInputs, String> {
    use ah_credentials::routing::{
        GovernedRepo, repo_policy_layers_from_views, routing_layers_from_views,
    };
    let routing = routing_layers_from_views(config.layers())?;
    let mut workspace_repositories = Vec::new();
    for repository in &closure.plan.repositories {
        workspace_repositories.push(GovernedRepo {
            id: repository.id.clone(),
            remote_url: Some(repository.url.clone()),
            path: Some(repository.path.clone()),
            policy_layers: repo_policy_layers_from_views(config.layers(), Some(&repository.id))?,
        });
    }
    Ok(crate::session_policy::RepoLlmPolicyInputs {
        workspace_repositories,
        parked: std::collections::BTreeSet::new(),
        history_exposed: Vec::new(),
        role: crate::session_policy::SessionRole::Implementation,
        routing,
        manager_policy: Default::default(),
        workspace_root_repository: None,
        configured_accounts: accounts.to_vec(),
        requested_account: None,
    })
}

/// What a preview reads.
pub struct PreviewContext<'a> {
    /// The configuration of the scope the profile resolves in.
    pub config: &'a EffectiveConfig,
    /// Workspaces of the caller's scope.
    pub workspaces: &'a dyn WorkspaceDirectory,
    /// The closure planner.
    pub planner: &'a dyn ClosurePlanner,
    /// Published revisions of the caller's scope.
    pub revisions: Option<&'a dyn RevisionSource>,
    /// The caller's tenancy.
    pub tenancy: Tenancy,
    /// The session's workspace repositories, parking, history and accounts,
    /// when the previewing side knows them (a local preview inside a
    /// workspace). With them the preview resolves the repository LLM policy as
    /// admission will, and a disjoint policy is a
    /// `disjoint-repository-llm-policy` error diagnostic.
    pub repo_llm_policy: Option<&'a crate::session_policy::RepoLlmPolicyInputs>,
    /// The caller's configured credential accounts (`RAR6`), for a caller that
    /// cannot supply whole [`PreviewContext::repo_llm_policy`] because it does
    /// not know the governed repositories until this preview plans them -- the
    /// server. Labels only: [`ConfiguredAccount`] is `{ agent, name, provider }`
    /// and carries no secret material.
    ///
    /// Empty leaves the policy exactly as `repo_llm_policy` left it. An empty
    /// inventory is not usable: no account could be bound, so every governed
    /// repository would read as refused.
    pub configured_accounts: &'a [ah_credentials::routing::ConfiguredAccount],
}

/// A resolved launch and what the preview learned about it.
#[derive(Clone, Debug)]
pub struct Resolution {
    /// The contract.
    pub contract: ResolvedExecutionContract,
    /// The workspace it names, when it resolved.
    pub workspace: Option<WorkspaceRef>,
    /// The sandbox profile it pins, when it resolved.
    pub sandbox: Option<PinnedSandboxProfile>,
}

/// Resolve the launch a preview request describes, and resolve its workspace
/// and sandbox profile. Reads only.
pub async fn resolve_request(
    context: &PreviewContext<'_>,
    request: &ExecutionProfilePreviewRequest,
) -> Resolution {
    let mut early = Vec::new();
    let mut pinned_revision = None;
    let mut pinned_document = None;
    let profile = match (&request.revision, &request.profile) {
        (Some(revision), _) => match context.revisions {
            None => {
                early.push(FieldDiagnostic::error(
                    "revision",
                    DiagnosticCode::UnknownRevision,
                    "published revisions are not available here",
                    Vec::new(),
                ));
                None
            }
            Some(source) => match source.revision(revision).await {
                Ok(Some((name, document))) => {
                    pinned_revision = Some(revision.clone());
                    let origin = FieldOrigin::Revision {
                        revision: revision.clone(),
                    };
                    let contribution = Contribution::from_body(origin, &document.fields);
                    pinned_document = Some(document);
                    Some(ResolvedProfile {
                        name,
                        merged: Merged::of(&[contribution]),
                        diagnostics: Vec::new(),
                    })
                }
                Ok(None) => {
                    early.push(FieldDiagnostic::error(
                        "revision",
                        DiagnosticCode::UnknownRevision,
                        format!("no published revision {revision}"),
                        Vec::new(),
                    ));
                    None
                }
                Err(message) => {
                    early.push(FieldDiagnostic::error(
                        "revision",
                        DiagnosticCode::UnknownRevision,
                        message,
                        Vec::new(),
                    ));
                    None
                }
            },
        },
        (None, Some(name)) => {
            match ExecutionProfileCatalog::from_config(context.config).resolve(name) {
                Ok(resolved) => Some(resolved),
                Err(diagnostic) => {
                    early.push(diagnostic);
                    None
                }
            }
        }
        (None, None) => None,
    };
    let inline = match &request.launch {
        Some(launch) => match normalize_create_task_request(launch, context.tenancy) {
            Ok(normalized) => Some(normalized.profile),
            Err(mut diagnostics) => {
                early.append(&mut diagnostics);
                None
            }
        },
        None => None,
    };
    let mut contract = resolve_contract(&LaunchSettings {
        profile,
        binding: None,
        overrides: request.overrides.clone(),
        inline,
        repo_llm_policy: context.repo_llm_policy.cloned(),
    });
    if let Some(revision) = pinned_revision {
        contract = contract.pinned_to(revision);
    }
    early.extend(crate::sudo_origin::refusals(
        &contract,
        pinned_document.as_ref(),
    ));
    for diagnostic in early {
        contract.push_diagnostic(diagnostic);
    }
    let body = contract.body();

    let mut workspace = None;
    if let Some(name) = &body.workspace {
        match context.workspaces.find(name).await {
            Ok(found) => workspace = Some(found),
            Err(message) => contract.push_diagnostic(FieldDiagnostic::error(
                "workspace",
                DiagnosticCode::UnknownWorkspace,
                message,
                contract.origins().remove("workspace").unwrap_or_default(),
            )),
        }
    }

    let mut sandbox = None;
    if let Some(name) = &body.sandbox_profile {
        let catalog = SandboxProfileCatalog::from_config(context.config);
        match catalog.normalize(name) {
            Ok(normalized) => {
                sandbox = Some(PinnedSandboxProfile {
                    name: name.clone(),
                    revision: normalized.revision.to_string(),
                    kind: normalized.kind().as_str().to_string(),
                });
            }
            Err(errors) => contract.push_diagnostic(FieldDiagnostic::error(
                "sandbox-profile",
                DiagnosticCode::UnknownSandboxProfile,
                errors.to_string(),
                contract.origins().remove("sandbox-profile").unwrap_or_default(),
            )),
        }
    }
    Resolution {
        contract,
        workspace,
        sandbox,
    }
}

fn closure_of(
    planned: &PlannedClosure,
    grant: Option<&BTreeSet<String>>,
    contract: &mut ResolvedExecutionContract,
) -> PreviewClosure {
    let grant_origins = contract.origins().remove("repositories").unwrap_or_default();
    let repositories = planned
        .plan
        .repositories
        .iter()
        .map(|repo| {
            let reasons: Vec<String> = repo.reasons.iter().map(ToString::to_string).collect();
            let in_grant = grant.is_none_or(|grant| grant.contains(&repo.id));
            if !in_grant {
                contract.push_diagnostic(FieldDiagnostic::error(
                    "repositories",
                    DiagnosticCode::ClosureOutsideGrant,
                    format!(
                        "the dependency closure adds {} ({}), which the repository grant does \
                         not include; grant it explicitly or narrow the projects",
                        repo.id,
                        reasons.join("; ")
                    ),
                    grant_origins.clone(),
                ));
            }
            ClosureRepository {
                id: repo.id.clone(),
                path: repo.path.clone(),
                url: repo.url.clone(),
                commit: repo.commit.clone(),
                reasons,
                in_grant,
            }
        })
        .collect();
    PreviewClosure {
        materializer: planned.materializer.clone(),
        snapshot_id: planned.plan.snapshot_id.clone(),
        source: ClosureSource {
            repository: planned.source.repository.clone(),
            revision: planned.source.revision.clone(),
            commit: planned.source.commit.clone(),
        },
        plan_isolation: planned.isolation.clone(),
        projects: planned.plan.projects.clone(),
        repositories,
        required_credentials: planned
            .plan
            .required_credentials
            .iter()
            .map(|credential| ClosureCredential {
                reference: credential.reference.clone(),
                repositories: credential.repositories.clone(),
            })
            .collect(),
        required_capabilities: planned.plan.required_capabilities.clone(),
    }
}

/// Preview a launch. Pure: see the module documentation.
pub async fn preview(
    context: &PreviewContext<'_>,
    request: &ExecutionProfilePreviewRequest,
) -> ExecutionProfilePreview {
    let Resolution {
        mut contract,
        workspace,
        sandbox,
    } = resolve_request(context, request).await;
    let body = contract.body();

    let mut closure = None;
    if let (Some(workspace), Some(projects)) = (&workspace, &body.projects) {
        let grant: Option<BTreeSet<String>> =
            body.repositories.as_ref().map(|list| list.iter().cloned().collect());
        match context.planner.plan(workspace, projects).await {
            Ok(planned) => {
                // `RAR6`: a caller that does not know the governed repositories
                // until this preview plans them cannot pass whole
                // `repo_llm_policy` into the resolution above -- the inputs
                // come from this closure, and the closure is planned from the
                // body that resolution produced. Given an account inventory,
                // resolve the policy here instead, so a preview answers what a
                // launch would. A malformed layer leaves it unresolved, exactly
                // as an absent inventory does.
                if context.repo_llm_policy.is_none() && !context.configured_accounts.is_empty() {
                    if let Ok(inputs) = preview_repo_llm_policy_inputs(
                        context.config,
                        &planned,
                        context.configured_accounts,
                    ) {
                        contract.apply_repo_llm_policy(&inputs);
                    }
                }
                closure = Some(closure_of(&planned, grant.as_ref(), &mut contract));
            }
            Err(reason) => contract.push_diagnostic(FieldDiagnostic::warning(
                "projects",
                DiagnosticCode::ClosureUnavailable,
                format!("the dependency closure cannot be previewed: {reason}"),
                contract.origins().remove("projects").unwrap_or_default(),
            )),
        }
    }

    let preview_workspace = workspace.as_ref().map(|w| PreviewWorkspace {
        id: w.id.clone(),
        name: w.name.clone(),
    });
    let revision = match &contract.profile_revision {
        Some(pinned) => Some(pinned.clone()),
        None => normalize_revision(&contract, preview_workspace.as_ref(), sandbox.as_ref())
            .ok()
            .map(|normalized| normalized.revision),
    };
    let executor = body.executor.clone().unwrap_or_default();
    let launchable = contract.is_launchable();
    ExecutionProfilePreview {
        profile: contract.profile.clone(),
        revision,
        fields: serde_json::to_value(&body).unwrap_or(Value::Null),
        origins: contract.origins(),
        llm_policy: contract.sealed_llm_policy(),
        executor_requirements: PreviewExecutorRequirements {
            requires: executor.requires.unwrap_or_default(),
            required_hosts: executor.required_hosts.unwrap_or_default(),
            sandbox_kind: sandbox.as_ref().map(|s| s.kind.clone()),
        },
        required_connections: PreviewConnections {
            credential_refs: body.credential_refs.clone().unwrap_or_default(),
            capabilities: body.capabilities.clone().unwrap_or_default(),
            materialization_credentials: closure
                .as_ref()
                .map(|c: &PreviewClosure| {
                    c.required_credentials.iter().map(|r| r.reference.clone()).collect()
                })
                .unwrap_or_default(),
        },
        sandbox,
        workspace: preview_workspace,
        closure,
        diagnostics: contract.diagnostics.clone(),
        launchable,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session_policy::{RepoLlmPolicyInputs, SessionRole, resolve_session_llm_policy};
    use ah_config_types::policy_floor::{ConfigScopeTier, ScopeRef};
    use ah_credentials::config::{
        ConfiguredAccount, GovernedRepo, ManagerLlmPolicyConfig, RepoLlmPolicyConfig,
        UpstreamLlmProvider,
    };

    fn strings(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    /// A workspace member whose `[repositories.<id>.llm-policy]` entry permits
    /// `allowed_accounts`, read at the trusted workspace-file scope.
    fn member(id: &str, allowed_accounts: &[&str]) -> GovernedRepo {
        GovernedRepo::new(id)
            .with_remote(format!("https://github.com/example/{id}.git"))
            .with_path(format!("/workspace/{id}"))
            .with_layer(
                ScopeRef::new("workspace-file", ConfigScopeTier::Configured),
                RepoLlmPolicyConfig {
                    allowed_accounts: Some(strings(allowed_accounts)),
                    ..RepoLlmPolicyConfig::default()
                },
            )
    }

    fn claude(name: &str) -> ConfiguredAccount {
        ConfiguredAccount::new("claude", name, Some(UpstreamLlmProvider::Anthropic))
    }

    fn inputs(members: Vec<GovernedRepo>) -> RepoLlmPolicyInputs {
        RepoLlmPolicyInputs {
            workspace_repositories: members,
            parked: BTreeSet::new(),
            history_exposed: Vec::new(),
            role: SessionRole::Implementation,
            routing: Vec::new(),
            manager_policy: ManagerLlmPolicyConfig::default(),
            workspace_root_repository: None,
            configured_accounts: vec![claude("shared-claude"), claude("personal-claude")],
            requested_account: None,
        }
    }

    /// `RAR6`: what `ah execution-profile preview` and `ah credentials resolve`
    /// print as JSON is the resolved policy, not a restatement of the request.
    ///
    /// Asserted on `ExecutionContract::sealed_llm_policy`, which is what
    /// `ExecutionProfilePreview::llm_policy` carries, so the field names here
    /// are the ones a caller parses.
    #[test]
    fn test_cli_execution_profile_preview_and_credentials_resolve_json() {
        // Two governed repositories whose permitted accounts intersect in one.
        let resolved = resolve_contract(&LaunchSettings {
            profile: None,
            binding: None,
            overrides: None,
            inline: None,
            repo_llm_policy: Some(inputs(vec![
                member("repo-a", &["shared-claude", "personal-claude"]),
                member("repo-b", &["shared-claude"]),
            ])),
        });
        let policy = resolved.sealed_llm_policy().expect("a resolved repository LLM policy");
        let json = serde_json::to_value(&policy).expect("the policy serializes");

        // The vacuity guard: every field a caller reads is present AND
        // non-empty. A resolution that answered "nothing" would satisfy a
        // mere `is_some`, which is the failure this guards against.
        let accounts = json["allowedAccounts"].as_array().expect("allowedAccounts");
        assert_eq!(
            accounts.iter().filter_map(|v| v.as_str()).collect::<Vec<_>>(),
            vec!["shared-claude"],
            "the intersection of the two repositories, not their union: {json}"
        );
        let governed = json["governedRepositories"].as_array().expect("governedRepositories");
        assert_eq!(
            governed.iter().filter_map(|v| v.as_str()).collect::<Vec<_>>(),
            vec!["repo-a", "repo-b"],
            "both governed repositories, sorted: {json}"
        );
        assert_eq!(
            json["associatedAccount"].as_str(),
            Some("shared-claude"),
            "the only permitted account is the one a launch binds: {json}"
        );
        assert!(
            json["allowedProviders"].as_array().is_some_and(|list| !list.is_empty()),
            "the providers the permitted account implies: {json}"
        );
    }

    /// The negative control: two repositories that permit disjoint accounts
    /// are refused, and the refusal names both of them -- an error that named
    /// neither would leave a reader guessing which pair conflicts.
    #[test]
    fn disjoint_repository_policies_are_refused_naming_both_repositories() {
        let error = resolve_session_llm_policy(
            &inputs(vec![
                member("repo-personal", &["personal-claude"]),
                member("repo-company-a", &["company-a-claude"]),
            ]),
            None,
            None,
        )
        .expect_err("disjoint policies cannot resolve");
        let message = error.to_string();
        assert!(
            message.contains("repo-personal") && message.contains("repo-company-a"),
            "the refusal names both conflicting repositories: {message}"
        );
    }
}
