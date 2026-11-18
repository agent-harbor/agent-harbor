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
//! Manager* comes from a [`ChangesSource`] (the session registry plus git),
//! installed once at start-up with [`install_changes_source`]. Until one is
//! installed the source is empty: no branches, no session.

use crate::{
    error::{ServerError, ServerResult},
    review_record::{BranchChanges, ManagerChanges, NeedsYouResponse},
};
use async_trait::async_trait;
use axum::{
    Json,
    extract::{Path, Query},
};
use serde::Deserialize;
use std::sync::{Arc, OnceLock};

/// Where the scope routes read branches from.
#[async_trait]
pub trait ChangesSource: Send + Sync {
    /// Every active branch the Manager created, directly or through its conversations,
    /// sessions and campaigns; `conversation` narrows to those one conversation led to.
    async fn manager_branches(
        &self,
        conversation: Option<&str>,
    ) -> anyhow::Result<Vec<BranchChanges>>;

    /// The branch a session works in, `None` when the session is unknown or has no branch.
    async fn session_branch(&self, session_id: &str) -> anyhow::Result<Option<BranchChanges>>;
}

/// The source used before a real one is installed.
pub struct EmptyChangesSource;

#[async_trait]
impl ChangesSource for EmptyChangesSource {
    async fn manager_branches(&self, _: Option<&str>) -> anyhow::Result<Vec<BranchChanges>> {
        Ok(Vec::new())
    }

    async fn session_branch(&self, _: &str) -> anyhow::Result<Option<BranchChanges>> {
        Ok(None)
    }
}

static SOURCE: OnceLock<Arc<dyn ChangesSource>> = OnceLock::new();

/// Installs the process's source; false when one was already installed.
pub fn install_changes_source(source: Arc<dyn ChangesSource>) -> bool {
    SOURCE.set(source).is_ok()
}

fn source() -> Arc<dyn ChangesSource> {
    SOURCE.get().cloned().unwrap_or_else(|| Arc::new(EmptyChangesSource))
}

#[derive(Debug, Deserialize)]
pub struct ManagerChangesQuery {
    pub conversation: Option<String>,
}

pub async fn manager_changes(
    Query(query): Query<ManagerChangesQuery>,
) -> ServerResult<Json<ManagerChanges>> {
    manager_changes_from(&*source(), query.conversation.as_deref()).await.map(Json)
}

pub async fn session_changes(Path(id): Path<String>) -> ServerResult<Json<BranchChanges>> {
    session_changes_from(&*source(), &id).await.map(Json)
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
        || handle
            .and_then(|h| h.rsplit_once('@'))
            .is_some_and(|(prefix, manager)| !prefix.is_empty() && !manager.trim().is_empty())
}

pub(crate) async fn manager_changes_from(
    source: &dyn ChangesSource,
    conversation: Option<&str>,
) -> ServerResult<ManagerChanges> {
    let branches = source
        .manager_branches(conversation)
        .await
        .map_err(|err| ServerError::Internal(format!("reading the Manager's branches: {err}")))?;
    Ok(ManagerChanges { branches })
}

pub(crate) async fn session_changes_from(
    source: &dyn ChangesSource,
    session_id: &str,
) -> ServerResult<BranchChanges> {
    source
        .session_branch(session_id)
        .await
        .map_err(|err| ServerError::Internal(format!("reading the session's branch: {err}")))?
        .ok_or_else(|| ServerError::SessionNotFound(session_id.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::review_record::{BranchStage, ReviewRecord};

    struct Fixed(Vec<BranchChanges>);

    #[async_trait]
    impl ChangesSource for Fixed {
        async fn manager_branches(
            &self,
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

        async fn session_branch(&self, id: &str) -> anyhow::Result<Option<BranchChanges>> {
            Ok(self.0.iter().find(|b| b.session_id.as_deref() == Some(id)).cloned())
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
    }

    #[tokio::test]
    async fn manager_scope_lists_every_branch_unless_a_conversation_filters() {
        let src = Fixed(vec![branch("a-one", "s1"), branch("b-two", "s2")]);
        let all = manager_changes_from(&src, None).await.unwrap();
        assert_eq!(all.branches.len(), 2, "both branches by default");
        let one = manager_changes_from(&src, Some("a")).await.unwrap();
        assert_eq!(one.branches.len(), 1);
    }

    #[tokio::test]
    async fn an_unknown_session_is_not_found_and_a_known_one_returns_its_branch() {
        let src = Fixed(vec![branch("a-one", "s1")]);
        assert!(matches!(
            session_changes_from(&src, "nope").await,
            Err(ServerError::SessionNotFound(_))
        ));
        assert_eq!(
            session_changes_from(&src, "s1").await.unwrap().branch,
            "a-one"
        );
    }

    #[tokio::test]
    async fn the_empty_source_and_the_needs_you_stub_answer_empty_lists() {
        assert!(
            manager_changes_from(&EmptyChangesSource, None)
                .await
                .unwrap()
                .branches
                .is_empty()
        );
        assert!(needs_you().await.0.items.is_empty());
    }
}
