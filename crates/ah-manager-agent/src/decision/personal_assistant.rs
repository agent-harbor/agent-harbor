// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Manager-Decision-Making **M5** — the Personal-Assistant agent role
//! (deliverable 3).
//!
//! Per `specs/External-Conversation-Routing.md` §"Two routing modes" a
//! private 1:1 DM is handled by a *personal-assistant* agent that "knows every
//! workspace the user can reach across all their tenants" and disambiguates per
//! prompt — this "can't be the same handler" as the workspace-pinned path
//! (`Manager-Agent-Invocations.md` §"Personal-assistant DM"). The role has
//! three responsibilities:
//!
//! 1. **list-workspaces** — surface the workspaces the DM user can reach (from
//!    the user→workspace reachability set) so the Manager can disambiguate;
//! 2. **dispatch-sub-prompt** — once a workspace is chosen, dispatch a
//!    sub-prompt into that workspace's coding agent / session;
//! 3. **persistent pinned-workspace** — remember the chosen workspace for the
//!    DM session so repeated messages don't re-ask.
//!
//! The role is deliberately storage-agnostic: the list-workspaces source and
//! the pinned-workspace store are seams ([`WorkspaceDirectory`] and
//! [`DmWorkspacePinStore`]) that production wires to the real
//! `chat_user_bindings` reachability set and DM-session pin table, while tests
//! inject in-memory doubles. The dispatch seam ([`SubPromptDispatcher`]) is how
//! the personal assistant actually acts in the chosen workspace.

use std::collections::HashMap;
use std::sync::Mutex;

use async_trait::async_trait;

use crate::decision::channel::{ReachableWorkspace, WorkspacePin};

/// Errors from the personal-assistant role.
#[derive(Debug, thiserror::Error)]
pub enum PersonalAssistantError {
    /// The user reaches no workspaces at all (nothing to act in / disambiguate).
    #[error("the user reaches no workspaces")]
    NoReachableWorkspaces,
    /// The requested workspace is not one the user can reach (tenant isolation
    /// invariant: never act in a workspace the user cannot reach).
    #[error("workspace {org_id}/{workspace_id} is not reachable by this user")]
    WorkspaceNotReachable {
        /// Owning tenant id.
        org_id: String,
        /// Workspace id.
        workspace_id: String,
    },
    /// A backing store / dispatch seam failed.
    #[error("personal-assistant backend error: {0}")]
    Backend(String),
}

/// The list-workspaces seam: the source of the workspaces a DM user can reach.
///
/// Production wires this to the `chat_user_bindings` reachability set (all
/// tenants + workspaces the user can reach); tests inject an in-memory double.
#[async_trait]
pub trait WorkspaceDirectory: Send + Sync {
    /// List every workspace `ah_user_id` can currently reach.
    async fn list_workspaces(
        &self,
        ah_user_id: &str,
    ) -> Result<Vec<ReachableWorkspace>, PersonalAssistantError>;
}

/// The persistent pinned-workspace seam: the DM session's chosen workspace.
///
/// Production wires this to a DM-session pin table so a chosen workspace
/// survives across messages in the same DM; tests inject an in-memory double.
#[async_trait]
pub trait DmWorkspacePinStore: Send + Sync {
    /// Read the workspace this DM session is pinned to, if any.
    async fn get_pin(
        &self,
        dm_session_id: &str,
    ) -> Result<Option<WorkspacePin>, PersonalAssistantError>;

    /// Pin `workspace` for `dm_session_id` (idempotent; replaces any prior pin).
    async fn set_pin(
        &self,
        dm_session_id: &str,
        workspace: &WorkspacePin,
    ) -> Result<(), PersonalAssistantError>;
}

/// The dispatch-sub-prompt seam: how the personal assistant acts in the chosen
/// workspace.
///
/// Production wires this to the workspace's coding-agent / session dispatch
/// (e.g. starting or steering a task via `Session::deliver`); tests record the
/// dispatch to assert the assistant acted in the right workspace.
#[async_trait]
pub trait SubPromptDispatcher: Send + Sync {
    /// Dispatch `prompt` into `workspace` and return a short description of what
    /// was started/steered (echoed back to the user).
    async fn dispatch(
        &self,
        workspace: &WorkspacePin,
        prompt: &str,
    ) -> Result<String, PersonalAssistantError>;
}

/// What resolving a DM turn produced.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DmResolution {
    /// The workspace was unambiguous (either already pinned, or the user reaches
    /// exactly one): the assistant may act in it directly. Carries the resolved
    /// pin and whether it was already pinned before this turn.
    Resolved {
        /// The resolved workspace.
        workspace: WorkspacePin,
        /// `true` if the workspace was already pinned for this DM session (no
        /// re-ask needed); `false` if it was newly pinned this turn.
        already_pinned: bool,
    },
    /// The workspace is ambiguous (the user reaches several and none is pinned):
    /// the assistant must **ask the user which workspace** before acting.
    /// Carries the choices to render.
    NeedsDisambiguation {
        /// The workspaces to present to the user.
        choices: Vec<ReachableWorkspace>,
    },
}

/// The Personal-Assistant agent role.
///
/// Ties the three seams together: list the reachable workspaces, resolve/ask
/// which one the DM concerns, pin it, and dispatch a sub-prompt into it.
pub struct PersonalAssistantRole {
    directory: std::sync::Arc<dyn WorkspaceDirectory>,
    pins: std::sync::Arc<dyn DmWorkspacePinStore>,
    dispatcher: std::sync::Arc<dyn SubPromptDispatcher>,
}

impl PersonalAssistantRole {
    /// Build the role over its three seams.
    pub fn new(
        directory: std::sync::Arc<dyn WorkspaceDirectory>,
        pins: std::sync::Arc<dyn DmWorkspacePinStore>,
        dispatcher: std::sync::Arc<dyn SubPromptDispatcher>,
    ) -> Self {
        Self {
            directory,
            pins,
            dispatcher,
        }
    }

    /// List the workspaces the DM user can reach (the list-workspaces tool).
    pub async fn list_workspaces(
        &self,
        ah_user_id: &str,
    ) -> Result<Vec<ReachableWorkspace>, PersonalAssistantError> {
        self.directory.list_workspaces(ah_user_id).await
    }

    /// Resolve which workspace a DM turn concerns.
    ///
    /// - An existing DM-session pin wins (no re-ask).
    /// - Otherwise, if the user reaches exactly one workspace, it is pinned and
    ///   resolved automatically.
    /// - Otherwise the turn needs disambiguation: the caller asks the user.
    pub async fn resolve(
        &self,
        dm_session_id: &str,
        ah_user_id: &str,
    ) -> Result<DmResolution, PersonalAssistantError> {
        // 1. An existing pin short-circuits — repeated messages don't re-ask.
        if let Some(pin) = self.pins.get_pin(dm_session_id).await? {
            return Ok(DmResolution::Resolved {
                workspace: pin,
                already_pinned: true,
            });
        }

        // 2. Load the reachable set.
        let reachable = self.directory.list_workspaces(ah_user_id).await?;
        if reachable.is_empty() {
            return Err(PersonalAssistantError::NoReachableWorkspaces);
        }

        // 3. A single reachable workspace is unambiguous: pin + resolve.
        if reachable.len() == 1 {
            let only = &reachable[0];
            let pin = WorkspacePin {
                org_id: only.org_id.clone(),
                workspace_id: only.workspace_id.clone(),
            };
            self.pins.set_pin(dm_session_id, &pin).await?;
            return Ok(DmResolution::Resolved {
                workspace: pin,
                already_pinned: false,
            });
        }

        // 4. Ambiguous: the caller must ask the user which workspace.
        Ok(DmResolution::NeedsDisambiguation { choices: reachable })
    }

    /// Pin `workspace` for a DM session after the user answered the
    /// disambiguation prompt. Enforces tenant isolation: the workspace MUST be
    /// one the user can reach.
    pub async fn select_workspace(
        &self,
        dm_session_id: &str,
        ah_user_id: &str,
        org_id: &str,
        workspace_id: &str,
    ) -> Result<WorkspacePin, PersonalAssistantError> {
        let reachable = self.directory.list_workspaces(ah_user_id).await?;
        let ok = reachable.iter().any(|w| w.org_id == org_id && w.workspace_id == workspace_id);
        if !ok {
            return Err(PersonalAssistantError::WorkspaceNotReachable {
                org_id: org_id.to_string(),
                workspace_id: workspace_id.to_string(),
            });
        }
        let pin = WorkspacePin {
            org_id: org_id.to_string(),
            workspace_id: workspace_id.to_string(),
        };
        self.pins.set_pin(dm_session_id, &pin).await?;
        Ok(pin)
    }

    /// Dispatch a sub-prompt into the pinned workspace (the dispatch-sub-prompt
    /// tool). Returns a short description of what was started/steered.
    pub async fn dispatch_sub_prompt(
        &self,
        workspace: &WorkspacePin,
        prompt: &str,
    ) -> Result<String, PersonalAssistantError> {
        self.dispatcher.dispatch(workspace, prompt).await
    }
}

/// An in-memory [`WorkspaceDirectory`] used by tests and simple single-user
/// deployments. Keyed by `ah_user_id`.
#[derive(Default)]
pub struct InMemoryWorkspaceDirectory {
    inner: Mutex<HashMap<String, Vec<ReachableWorkspace>>>,
}

impl InMemoryWorkspaceDirectory {
    /// A fresh, empty directory.
    pub fn new() -> Self {
        Self::default()
    }

    /// Set the reachable workspaces for a user (builder-friendly).
    pub fn with_user(self, ah_user_id: &str, workspaces: Vec<ReachableWorkspace>) -> Self {
        self.inner.lock().unwrap().insert(ah_user_id.to_string(), workspaces);
        self
    }
}

#[async_trait]
impl WorkspaceDirectory for InMemoryWorkspaceDirectory {
    async fn list_workspaces(
        &self,
        ah_user_id: &str,
    ) -> Result<Vec<ReachableWorkspace>, PersonalAssistantError> {
        Ok(self.inner.lock().unwrap().get(ah_user_id).cloned().unwrap_or_default())
    }
}

/// An in-memory [`DmWorkspacePinStore`] used by tests and simple deployments.
/// Keyed by `dm_session_id`.
#[derive(Default)]
pub struct InMemoryDmWorkspacePinStore {
    inner: Mutex<HashMap<String, WorkspacePin>>,
}

impl InMemoryDmWorkspacePinStore {
    /// A fresh, empty pin store.
    pub fn new() -> Self {
        Self::default()
    }
}

#[async_trait]
impl DmWorkspacePinStore for InMemoryDmWorkspacePinStore {
    async fn get_pin(
        &self,
        dm_session_id: &str,
    ) -> Result<Option<WorkspacePin>, PersonalAssistantError> {
        Ok(self.inner.lock().unwrap().get(dm_session_id).cloned())
    }

    async fn set_pin(
        &self,
        dm_session_id: &str,
        workspace: &WorkspacePin,
    ) -> Result<(), PersonalAssistantError> {
        self.inner.lock().unwrap().insert(dm_session_id.to_string(), workspace.clone());
        Ok(())
    }
}

/// A recording [`SubPromptDispatcher`] used by tests: captures every dispatch.
#[derive(Default)]
pub struct RecordingSubPromptDispatcher {
    calls: Mutex<Vec<(WorkspacePin, String)>>,
}

impl RecordingSubPromptDispatcher {
    /// A fresh recorder.
    pub fn new() -> Self {
        Self::default()
    }

    /// The `(workspace, prompt)` dispatches captured so far, in call order.
    pub fn calls(&self) -> Vec<(WorkspacePin, String)> {
        self.calls.lock().unwrap().clone()
    }
}

#[async_trait]
impl SubPromptDispatcher for RecordingSubPromptDispatcher {
    async fn dispatch(
        &self,
        workspace: &WorkspacePin,
        prompt: &str,
    ) -> Result<String, PersonalAssistantError> {
        self.calls.lock().unwrap().push((workspace.clone(), prompt.to_string()));
        Ok(format!(
            "dispatched to {}/{}",
            workspace.org_id, workspace.workspace_id
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    fn ws(tenant: &str, id: &str) -> ReachableWorkspace {
        ReachableWorkspace {
            org_id: tenant.into(),
            workspace_id: id.into(),
            display_name: id.into(),
            recent_activity: None,
        }
    }

    fn role(
        dir: InMemoryWorkspaceDirectory,
    ) -> (
        PersonalAssistantRole,
        Arc<RecordingSubPromptDispatcher>,
        Arc<InMemoryDmWorkspacePinStore>,
    ) {
        let dispatcher = Arc::new(RecordingSubPromptDispatcher::new());
        let pins = Arc::new(InMemoryDmWorkspacePinStore::new());
        let role = PersonalAssistantRole::new(Arc::new(dir), pins.clone(), dispatcher.clone());
        (role, dispatcher, pins)
    }

    #[tokio::test]
    async fn single_reachable_workspace_resolves_and_pins() {
        let dir = InMemoryWorkspaceDirectory::new().with_user("u-1", vec![ws("t-1", "acme/web")]);
        let (role, _d, pins) = role(dir);
        let r = role.resolve("dm-1", "u-1").await.expect("resolve");
        match r {
            DmResolution::Resolved {
                workspace,
                already_pinned,
            } => {
                assert_eq!(workspace.workspace_id, "acme/web");
                assert!(!already_pinned, "first turn newly pins");
            }
            _ => panic!("expected resolved"),
        }
        // The pin persisted.
        let pin = pins.get_pin("dm-1").await.unwrap().unwrap();
        assert_eq!(pin.workspace_id, "acme/web");
    }

    #[tokio::test]
    async fn multiple_reachable_workspaces_need_disambiguation() {
        let dir = InMemoryWorkspaceDirectory::new()
            .with_user("u-1", vec![ws("t-1", "acme/web"), ws("t-1", "acme/infra")]);
        let (role, _d, _p) = role(dir);
        let r = role.resolve("dm-1", "u-1").await.expect("resolve");
        match r {
            DmResolution::NeedsDisambiguation { choices } => {
                assert_eq!(choices.len(), 2);
            }
            _ => panic!("expected disambiguation"),
        }
    }

    #[tokio::test]
    async fn existing_pin_short_circuits_reask() {
        let dir = InMemoryWorkspaceDirectory::new()
            .with_user("u-1", vec![ws("t-1", "acme/web"), ws("t-1", "acme/infra")]);
        let (role, _d, _p) = role(dir);
        // First the user disambiguates and selects acme/infra.
        role.select_workspace("dm-1", "u-1", "t-1", "acme/infra").await.expect("select");
        // A later turn on the same DM resolves without re-asking.
        let r = role.resolve("dm-1", "u-1").await.expect("resolve");
        match r {
            DmResolution::Resolved {
                workspace,
                already_pinned,
            } => {
                assert_eq!(workspace.workspace_id, "acme/infra");
                assert!(already_pinned);
            }
            _ => panic!("expected resolved from pin"),
        }
    }

    #[tokio::test]
    async fn selecting_unreachable_workspace_is_rejected() {
        let dir = InMemoryWorkspaceDirectory::new().with_user("u-1", vec![ws("t-1", "acme/web")]);
        let (role, _d, _p) = role(dir);
        let err = role
            .select_workspace("dm-1", "u-1", "t-9", "other/ws")
            .await
            .expect_err("must reject unreachable");
        assert!(matches!(
            err,
            PersonalAssistantError::WorkspaceNotReachable { .. }
        ));
    }

    #[tokio::test]
    async fn no_reachable_workspaces_errors() {
        let dir = InMemoryWorkspaceDirectory::new();
        let (role, _d, _p) = role(dir);
        let err = role.resolve("dm-1", "u-1").await.expect_err("must error");
        assert!(matches!(err, PersonalAssistantError::NoReachableWorkspaces));
    }

    #[tokio::test]
    async fn dispatch_sub_prompt_records_workspace() {
        let dir = InMemoryWorkspaceDirectory::new().with_user("u-1", vec![ws("t-1", "acme/web")]);
        let (role, dispatcher, _p) = role(dir);
        let r = role.resolve("dm-1", "u-1").await.expect("resolve");
        let workspace = match r {
            DmResolution::Resolved { workspace, .. } => workspace,
            _ => panic!("expected resolved"),
        };
        let desc = role
            .dispatch_sub_prompt(&workspace, "run the test suite")
            .await
            .expect("dispatch");
        assert!(desc.contains("acme/web"));
        let calls = dispatcher.calls();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].0.workspace_id, "acme/web");
        assert_eq!(calls[0].1, "run the test suite");
    }

    /// Tenant isolation holds per workspace, not per org: a workspace the
    /// user cannot reach is refused, and nothing is pinned, even when the
    /// user reaches another workspace of the same org.
    #[tokio::test]
    async fn an_unreachable_workspace_of_a_reachable_org_is_rejected() {
        let dir = InMemoryWorkspaceDirectory::new().with_user("u-1", vec![ws("t-1", "acme/web")]);
        let (role, _d, pins) = role(dir);
        let err = role
            .select_workspace("dm-1", "u-1", "t-1", "acme/payroll")
            .await
            .expect_err("must reject a workspace the user cannot reach");
        assert!(
            matches!(
                &err,
                PersonalAssistantError::WorkspaceNotReachable { org_id, workspace_id }
                    if org_id == "t-1" && workspace_id == "acme/payroll"
            ),
            "{err:?}"
        );
        assert_eq!(pins.get_pin("dm-1").await.unwrap(), None);
    }
}
