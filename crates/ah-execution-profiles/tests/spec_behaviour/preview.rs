// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The pure preview (`specs/Execution-Profiles.md` § "Pure preview"): the
//! dependency closure, with whether the repository grant covers each of its
//! repositories, and the repository LLM policy, which a preview resolves over
//! that closure only when the caller reports its configured accounts.

use ah_credentials::config::{ConfiguredAccount, UpstreamLlmProvider};
use ah_execution_profiles::Tenancy;
use ah_execution_profiles::preview::{
    ClosurePlanner, PlannedClosure, PreviewContext, WorkspaceDirectory, WorkspaceRef, preview,
};
use ah_project_materializer::protocol::ClosureReason;
use ah_rest_api_contract::{
    DiagnosticCode, DiagnosticSeverity, ExecutionProfilePreview, ExecutionProfilePreviewRequest,
};
use async_trait::async_trait;
use config_core::Scope;
use serde_json::json;

use crate::support::{has, layer, loaded, planned, planned_repository};

/// The caller's scope has one workspace, `monorepo`.
struct Monorepo;

#[async_trait]
impl WorkspaceDirectory for Monorepo {
    async fn find(&self, name_or_id: &str) -> Result<WorkspaceRef, String> {
        match name_or_id {
            "monorepo" => Ok(WorkspaceRef {
                id: "ws_01JABCDEFGHJKMNPQRSTVWXYZ0".into(),
                name: "monorepo".into(),
                source: None,
                materializer: None,
            }),
            other => Err(format!("no workspace {other}")),
        }
    }
}

/// A planner answering with the closure the materializer's pure `plan`
/// computed from the recorded resolution snapshot.
struct Recorded(PlannedClosure);

#[async_trait]
impl ClosurePlanner for Recorded {
    async fn plan(
        &self,
        _workspace: &WorkspaceRef,
        _projects: &[String],
    ) -> Result<PlannedClosure, String> {
        Ok(self.0.clone())
    }
}

/// The closure of project `app`: its member `app-repo` and, when
/// `with_dependency`, the `secrets` repository `app-repo` depends on.
fn closure(with_dependency: bool) -> PlannedClosure {
    let mut repositories = vec![planned_repository(
        "app-repo",
        vec![ClosureReason::Project {
            project: "app".into(),
        }],
    )];
    if with_dependency {
        repositories.push(planned_repository(
            "secrets",
            vec![ClosureReason::Dependency {
                of: "app-repo".into(),
            }],
        ));
    }
    planned(repositories, &[])
}

/// Preview profile `triage` (workspace `monorepo`, project `app`, repository
/// grant `app-repo`) over `recorded`, for a caller reporting `accounts`.
async fn preview_triage(
    recorded: PlannedClosure,
    accounts: &[ConfiguredAccount],
) -> ExecutionProfilePreview {
    let config = loaded(&[layer(
        Scope::DbOrg,
        json!({
            "triage": {
                "workspace": "monorepo",
                "projects": ["app"],
                "repositories": ["app-repo"],
            },
        }),
    )]);
    let planner = Recorded(recorded);
    let context = PreviewContext {
        config: &config,
        workspaces: &Monorepo,
        planner: &planner,
        revisions: None,
        tenancy: Tenancy::SingleTenant,
        repo_llm_policy: None,
        configured_accounts: accounts,
    };
    let request = ExecutionProfilePreviewRequest {
        profile: Some("triage".into()),
        ..ExecutionProfilePreviewRequest::default()
    };
    preview(&context, &request).await
}

/// `(id, in_grant)` of each repository of the preview's closure.
fn grant_coverage(preview: &ExecutionProfilePreview) -> Vec<(String, bool)> {
    preview
        .closure
        .as_ref()
        .expect("the closure was planned")
        .repositories
        .iter()
        .map(|repository| (repository.id.clone(), repository.in_grant))
        .collect()
}

/// The preview returns the dependency closure with "each repository with its
/// reasons and whether the grant covers it; a dependency outside the grant is
/// a `closure-outside-grant` error" naming the repository and why it was
/// added, so the launch is not launchable. A closure the grant covers is no
/// refusal.
///
/// Kills `preview.rs` `delete !` in `closure_of`.
#[tokio::test]
async fn test_preview_a_dependency_outside_the_grant_is_refused_by_name() {
    let outside = preview_triage(closure(true), &[]).await;
    assert_eq!(
        grant_coverage(&outside),
        [
            ("app-repo".to_string(), true),
            ("secrets".to_string(), false)
        ]
    );
    let refusals: Vec<_> = outside
        .diagnostics
        .iter()
        .filter(|d| d.code == DiagnosticCode::ClosureOutsideGrant)
        .collect();
    assert_eq!(refusals.len(), 1, "{:?}", outside.diagnostics);
    let refusal = refusals[0];
    assert_eq!(refusal.field, "repositories");
    assert_eq!(refusal.severity, DiagnosticSeverity::Error);
    assert!(
        refusal.message.contains("adds secrets (dependency of app-repo)"),
        "the refusal names the repository and why it was added: {}",
        refusal.message
    );
    assert!(!outside.launchable);

    let inside = preview_triage(closure(false), &[]).await;
    assert_eq!(grant_coverage(&inside), [("app-repo".to_string(), true)]);
    assert!(
        !has(
            &inside.diagnostics,
            "repositories",
            DiagnosticCode::ClosureOutsideGrant
        ),
        "{:?}",
        inside.diagnostics
    );
    assert!(inside.launchable, "{:?}", inside.diagnostics);
}

/// A caller that does not know the governed repositories until the preview
/// plans them reports its configured accounts instead, and the preview then
/// resolves the repository LLM policy over the planned closure, as a launch
/// would (`RAR6`). A caller that reports no accounts leaves the policy
/// unresolved: no policy and no refusal ("a launch that reports no accounts
/// leaves the policy unresolved on the server"), because an empty inventory
/// could bind no account and would read every governed repository as
/// refused.
///
/// Kills `preview.rs` `replace && with ||` in `preview`.
#[tokio::test]
async fn test_preview_resolves_the_llm_policy_only_for_reported_accounts() {
    let unreported = preview_triage(closure(false), &[]).await;
    assert_eq!(unreported.llm_policy, None);
    assert!(
        !has(
            &unreported.diagnostics,
            "repositories",
            DiagnosticCode::DisjointRepositoryLlmPolicy
        ),
        "{:?}",
        unreported.diagnostics
    );
    assert!(unreported.launchable, "{:?}", unreported.diagnostics);

    let accounts = [ConfiguredAccount::new(
        "claude",
        "team-claude",
        Some(UpstreamLlmProvider::Anthropic),
    )];
    let reported = preview_triage(closure(false), &accounts).await;
    let policy = reported
        .llm_policy
        .unwrap_or_else(|| panic!("resolved over the closure: {:?}", reported.diagnostics));
    assert_eq!(policy.governed_repositories, ["app-repo"]);
    assert!(!policy.allowed_accounts.is_empty(), "{policy:?}");
}
