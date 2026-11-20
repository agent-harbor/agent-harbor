// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The changes sidebar's scope routes (Task-Details-Review-Sidebar.md RS-AREQ10,
//! RS-AREQ12, RS-AREQ14):
//!
//! - `GET /api/v1/manager/changes[?conversation=<id>]`: every active branch the
//!   workspace's Manager created, each grouped per milestone and per commit;
//! - `GET /api/v1/sessions/{id}/changes`: one branch session's changes;
//! - `GET /api/v1/changes/needs-you`: the "Needs you" strip, empty until Inbox
//!   Prioritization M16 (`session_wait_state`) is on `agents`.
//!
//! The record derivation is `review_record`; what is *active* and *created by the
//! Manager* comes from a [`ChangesSource`]: per request, the session registry of the
//! caller's tenant and team ([`StoreDirectory`]) plus git ([`GitCli`]), so the
//! scoping is structural and no process-wide state is involved.

use crate::{
    branch_git::GitCli,
    changes_source::{RegistryChangesSource, SessionDirectory, SessionRecord},
    error::{ServerError, ServerResult},
    handlers::{agentharborfs::tenant_id_string, sessions::allow_unscoped_sessions},
    review_record::{BranchChanges, BranchStage, ManagerChanges, NeedsYouResponse},
    session_handles,
    state::AppState,
};
use ah_local_db::TenantContext;
use ah_rest_api_contract::{FilterQuery, SessionStatus};
use async_trait::async_trait;
use axum::{
    Extension, Json,
    extract::{Path, Query, State},
};
use serde::Deserialize;

/// What the registry says about the branch of one session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionBranch {
    /// No such session in the tenant.
    Unknown,
    /// The session exists but works on no branch (the root Manager session).
    NoBranch,
    Branch(Box<BranchChanges>),
}

/// Where the scope routes read branches from. Every read is scoped to the caller's
/// tenant: the source is process-wide, the data it returns is not.
#[async_trait]
pub trait ChangesSource: Send + Sync {
    /// Every active branch the tenant's Manager created, directly or through its
    /// conversations, sessions and campaigns; `conversation` narrows to those one
    /// conversation led to.
    async fn manager_branches(
        &self,
        tenant: &TenantContext,
        conversation: Option<&str>,
    ) -> anyhow::Result<Vec<BranchChanges>>;

    async fn session_branch(
        &self,
        tenant: &TenantContext,
        session_id: &str,
    ) -> anyhow::Result<SessionBranch>;
}

/// The source used before a real one is installed.
pub struct EmptyChangesSource;

#[async_trait]
impl ChangesSource for EmptyChangesSource {
    async fn manager_branches(
        &self,
        _: &TenantContext,
        _: Option<&str>,
    ) -> anyhow::Result<Vec<BranchChanges>> {
        Ok(Vec::new())
    }

    async fn session_branch(&self, _: &TenantContext, _: &str) -> anyhow::Result<SessionBranch> {
        Ok(SessionBranch::Unknown)
    }
}

#[derive(Debug, Deserialize)]
pub struct ManagerChangesQuery {
    pub conversation: Option<String>,
}

pub async fn manager_changes(
    Extension(tenant): Extension<TenantContext>,
    Extension(team): Extension<ah_local_db::TeamContext>,
    State(state): State<AppState>,
    Query(query): Query<ManagerChangesQuery>,
) -> ServerResult<Json<ManagerChanges>> {
    let source = registry_source(&state, &team);
    manager_changes_from(&source, &tenant, query.conversation.as_deref())
        .await
        .map(Json)
}

pub async fn session_changes(
    Extension(tenant): Extension<TenantContext>,
    Extension(team): Extension<ah_local_db::TeamContext>,
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ServerResult<Json<BranchChanges>> {
    let source = registry_source(&state, &team);
    session_changes_from(&source, &tenant, &id).await.map(Json)
}

fn registry_source(
    state: &AppState,
    team: &ah_local_db::TeamContext,
) -> RegistryChangesSource<StoreDirectory, GitCli> {
    RegistryChangesSource::new(
        StoreDirectory {
            state: state.clone(),
            team: team.team().map(|t| t.as_str().to_string()),
        },
        GitCli,
    )
}

/// Whether a handle names a Manager role's session: `fleet-manager`, or a campaign
/// manager's `<plan>-manager` / `manager-<plan>` alias (Manager-Agent.md § Manager Roles).
/// Only the fallback of [`is_manager_session`].
pub fn is_manager_handle(handle: &str) -> bool {
    let name = handle.rsplit_once(':').map_or(handle, |(_, n)| n);
    let name = name.split('@').next().unwrap_or(name);
    name == "fleet-manager" || name.ends_with("-manager") || name.starts_with("manager-")
}

/// Whether a session is a Manager session: the task label `ah.manager.role` is the role
/// mark (the one the inbox and the Manager-only command gate read); a session without it
/// falls back to the handle-name heuristic ([`is_manager_handle`]), for Managers started
/// before the label existed. (agent-upgrades, 2026-11-18.) The one place to change the rule.
pub fn is_manager_session(
    labels: &std::collections::HashMap<String, String>,
    handle: Option<&str>,
) -> bool {
    match labels.get(crate::manager_session::MANAGER_ROLE_LABEL) {
        Some(role) => !role.trim().is_empty(),
        None => handle.is_some_and(is_manager_handle),
    }
}

fn stage_of(status: &SessionStatus) -> (BranchStage, bool) {
    match status {
        SessionStatus::Failed | SessionStatus::Cancelled | SessionStatus::Stopped => {
            (BranchStage::Working, false)
        }
        SessionStatus::Completed => (BranchStage::WaitingForReview, true),
        _ => (BranchStage::Working, true),
    }
}

/// The tenant's and team's session registry as a [`SessionDirectory`].
pub struct StoreDirectory {
    state: AppState,
    team: Option<String>,
}

#[async_trait]
impl SessionDirectory for StoreDirectory {
    async fn sessions(&self, tenant: &TenantContext) -> anyhow::Result<Vec<SessionRecord>> {
        let sessions = self
            .state
            .session_store
            .list_sessions_for_team(
                &FilterQuery::default(),
                &tenant_id_string(tenant),
                self.team.as_deref(),
                allow_unscoped_sessions(&self.state),
            )
            .await?;
        let ids: Vec<&str> = sessions.iter().map(|s| s.id.as_str()).collect();
        let handles = session_handles::handle_views(&self.state.db, tenant, &ids).await?;
        Ok(sessions
            .into_iter()
            .map(|s| {
                let handle = handles.get(&s.id).map(|h| h.display.clone());
                let (stage, active) = stage_of(&s.status);
                SessionRecord {
                    is_manager: is_manager_session(&s.task.labels, handle.as_deref()),
                    handle,
                    parent_session_ids: s.parent_session_ids.clone(),
                    workspace: Some(crate::local_workspace::local_mount_path(&s))
                        .filter(|path| !path.is_empty())
                        .map(std::path::PathBuf::from),
                    branch: s.vcs.branch.clone(),
                    stage,
                    active,
                    id: s.id,
                }
            })
            .collect())
    }
}

/// `{ "items": [] }` until the persisted wait state exists.
pub async fn needs_you() -> Json<NeedsYouResponse> {
    Json(NeedsYouResponse::default())
}

/// Whether a session counts as created by the workspace's Manager (RS-AREQ10; rule
/// from agent-upgrades, 2026-11-18). Kept in this one place so the rule is easy to change.
///
/// A session counts when (a) its parent chain reaches a Manager session, or (b) its
/// handle names a Manager as its launcher: the `@<manager>` suffix of fleet handles such
/// as `nixos-ci-bare-002:ux-ledger@agent-upgrades`, which is how today's managers create
/// sessions. Its branch is the one its workspace has checked out.
pub fn created_by_manager(handle: Option<&str>, parent_chain_reaches_manager: bool) -> bool {
    parent_chain_reaches_manager
        || handle.and_then(|h| h.rsplit_once('@')).is_some_and(|(prefix, manager)| {
            // `host:window@manager`: a ':' after the '@' means the '@' belongs to something else.
            !prefix.is_empty() && !manager.trim().is_empty() && !manager.contains(':')
        })
}

pub(crate) async fn manager_changes_from(
    source: &dyn ChangesSource,
    tenant: &TenantContext,
    conversation: Option<&str>,
) -> ServerResult<ManagerChanges> {
    let branches = source
        .manager_branches(tenant, conversation)
        .await
        .map_err(|err| ServerError::Internal(format!("reading the Manager's branches: {err}")))?;
    Ok(ManagerChanges { branches })
}

/// The branch of one session. A session that exists but works on no branch answers an
/// empty record with no branch name, so a client can tell it from a mistyped id (404).
pub(crate) async fn session_changes_from(
    source: &dyn ChangesSource,
    tenant: &TenantContext,
    session_id: &str,
) -> ServerResult<BranchChanges> {
    match source
        .session_branch(tenant, session_id)
        .await
        .map_err(|err| ServerError::Internal(format!("reading the session's branch: {err}")))?
    {
        SessionBranch::Branch(branch) => Ok(*branch),
        SessionBranch::NoBranch => Ok(BranchChanges {
            repo: String::new(),
            branch: String::new(),
            session_id: Some(session_id.to_string()),
            session_alias: None,
            stage: crate::review_record::BranchStage::Working,
            record: crate::review_record::ReviewRecord::default(),
            by_milestone: Vec::new(),
            by_commit: Vec::new(),
        }),
        SessionBranch::Unknown => Err(ServerError::SessionNotFound(session_id.to_string())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::review_record::{BranchStage, ReviewRecord};
    use ah_local_db::TenantId;

    fn tenant() -> TenantContext {
        TenantContext::new(TenantId::new("123e4567-e89b-12d3-a456-426614174000").unwrap())
    }

    struct Fixed(Vec<BranchChanges>);

    #[async_trait]
    impl ChangesSource for Fixed {
        async fn manager_branches(
            &self,
            _: &TenantContext,
            conversation: Option<&str>,
        ) -> anyhow::Result<Vec<BranchChanges>> {
            // a conversation filter narrows; the default shows every branch
            Ok(self
                .0
                .iter()
                .filter(|b| conversation.is_none_or(|c| b.branch.starts_with(c)))
                .cloned()
                .collect())
        }

        async fn session_branch(
            &self,
            _: &TenantContext,
            id: &str,
        ) -> anyhow::Result<SessionBranch> {
            if id == "root" {
                return Ok(SessionBranch::NoBranch);
            }
            Ok(self
                .0
                .iter()
                .find(|b| b.session_id.as_deref() == Some(id))
                .cloned()
                .map_or(SessionBranch::Unknown, |b| {
                    SessionBranch::Branch(Box::new(b))
                }))
        }
    }

    fn branch(name: &str, session: &str) -> BranchChanges {
        BranchChanges {
            repo: "agent-harbor".into(),
            branch: name.into(),
            session_id: Some(session.into()),
            session_alias: None,
            stage: BranchStage::Working,
            record: ReviewRecord::default(),
            by_milestone: vec![],
            by_commit: vec![],
        }
    }

    #[test]
    fn a_session_is_manager_created_by_ancestry_or_by_an_at_manager_handle() {
        assert!(
            created_by_manager(None, true),
            "parent chain reaches a Manager"
        );
        assert!(created_by_manager(
            Some("nixos-ci-bare-002:ux-ledger@agent-upgrades"),
            false
        ));
        assert!(!created_by_manager(
            Some("nixos-ci-bare-002:ux-ledger"),
            false
        ));
        assert!(
            !created_by_manager(Some("window@"), false),
            "empty launcher"
        );
        assert!(!created_by_manager(Some("@mgr"), false), "no session part");
        assert!(!created_by_manager(None, false));
        assert!(
            !created_by_manager(Some("user@host:window"), false),
            "an '@' that is not a launcher"
        );
    }

    #[test]
    fn manager_handles_are_the_fleet_manager_and_campaign_manager_aliases() {
        assert!(is_manager_handle("host:fleet-manager"));
        assert!(is_manager_handle("fleet-manager"));
        assert!(is_manager_handle("host:fm16-manager@boss"));
        assert!(is_manager_handle("host:manager-fm16"));
        assert!(!is_manager_handle("host:ux-ledger@agent-upgrades"));
        assert!(!is_manager_handle("host:managerial"));
    }

    #[test]
    fn the_role_label_marks_a_manager_session_and_the_handle_is_only_a_fallback() {
        use std::collections::HashMap;
        let label = |v: &str| {
            HashMap::from([(
                crate::manager_session::MANAGER_ROLE_LABEL.to_string(),
                v.to_string(),
            )])
        };
        // the label wins, whatever the handle says
        assert!(is_manager_session(
            &label("evaluation"),
            Some("host:ux-ledger")
        ));
        assert!(is_manager_session(&label("fleet"), None));
        assert!(
            !is_manager_session(&label(" "), Some("host:fleet-manager")),
            "an empty label is a label: not a Manager, no fallback"
        );
        // no label: the handle heuristic decides
        assert!(is_manager_session(
            &HashMap::new(),
            Some("host:fleet-manager")
        ));
        assert!(!is_manager_session(
            &HashMap::new(),
            Some("host:ux-ledger@boss")
        ));
        assert!(!is_manager_session(&HashMap::new(), None));
    }

    #[tokio::test]
    async fn a_session_with_no_branch_is_an_empty_record_not_a_404() {
        let src = Fixed(vec![]);
        let got = session_changes_from(&src, &tenant(), "root").await.unwrap();
        assert!(got.branch.is_empty() && got.by_commit.is_empty());
        assert_eq!(got.session_id.as_deref(), Some("root"));
    }

    #[tokio::test]
    async fn manager_scope_lists_every_branch_unless_a_conversation_filters() {
        let src = Fixed(vec![branch("a-one", "s1"), branch("b-two", "s2")]);
        let all = manager_changes_from(&src, &tenant(), None).await.unwrap();
        assert_eq!(all.branches.len(), 2, "both branches by default");
        let one = manager_changes_from(&src, &tenant(), Some("a")).await.unwrap();
        assert_eq!(one.branches.len(), 1);
    }

    #[tokio::test]
    async fn an_unknown_session_is_not_found_and_a_known_one_returns_its_branch() {
        let src = Fixed(vec![branch("a-one", "s1")]);
        assert!(matches!(
            session_changes_from(&src, &tenant(), "nope").await,
            Err(ServerError::SessionNotFound(_))
        ));
        assert_eq!(
            session_changes_from(&src, &tenant(), "s1").await.unwrap().branch,
            "a-one"
        );
    }

    #[tokio::test]
    async fn the_empty_source_and_the_needs_you_stub_answer_empty_lists() {
        assert!(
            manager_changes_from(&EmptyChangesSource, &tenant(), None)
                .await
                .unwrap()
                .branches
                .is_empty()
        );
        assert!(needs_you().await.0.items.is_empty());
    }
}
