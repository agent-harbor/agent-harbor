// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Claude Code cloud as the first [`CloudService`]
//! (`specs/Cloud-Environments.md` § The `CloudService` trait and the
//! registry, CENV-D4).
//!
//! It is a thin adapter over [`CloudClient`] and [`derive_state`]: the
//! routes the CLD milestones built keep their own code, and this maps them
//! onto the trait. What Claude Code does not offer through an API is
//! answered [`ServiceError::Unsupported`], naming what provides it:
//!
//! * writing an environment: whether `POST
//!   /v1/environment_providers/cloud/create` takes a setup script is a
//!   CENV-M0 probe, and no call edits one (the browser route is CLD-M15);
//! * launching: `claude --cloud` runs in a pty per account through `ah cloud
//!   launch` (CLD-AREQ7), which owns the slots, locks and host gate.

use ah_cloud_sessions::cloud_service::{
    Account, Answer, Binding, CloudService, Cursor, EnvironmentRef, PendingRequest,
    ServiceCapabilities, ServiceError, ServiceEvent, SessionRef, TaskResult, TaskSpec, UserMessage,
    unsupported,
};
use ah_cloud_sessions::{RenderedEnvironment, ServiceId};

use crate::client::{ApprovalAnswer, CloudClient};
use crate::error::CloudError;
use crate::state::{EventFacts, derive_state};

/// Claude Code cloud through one account's [`CloudClient`].
pub struct ClaudeService {
    client: CloudClient,
    /// The account's organization uuid (`x-organization-uuid`), which the
    /// environment listing needs.
    organization: Option<String>,
}

impl ClaudeService {
    /// The service over `client`; `organization` enables
    /// `list_environments`.
    pub fn new(client: CloudClient, organization: Option<String>) -> Self {
        Self {
            client,
            organization,
        }
    }
}

fn service_error(error: CloudError) -> ServiceError {
    ServiceError::Service {
        service: ServiceId::Claude,
        code: error.code().to_string(),
        message: error.to_string(),
    }
}

/// The poll cursor: the highest event `sequence_num` read, as text.
fn cursor_seq(cursor: &Cursor) -> Option<u64> {
    cursor.0.as_deref().and_then(|s| s.parse().ok())
}

#[async_trait::async_trait]
impl CloudService for ClaudeService {
    fn id(&self) -> ServiceId {
        ServiceId::Claude
    }

    fn capabilities(&self) -> ServiceCapabilities {
        ServiceCapabilities {
            apply_environment: false,
            list_environments: self.organization.is_some(),
            launch: false,
            follow: true,
            send: true,
            answer: true,
        }
    }

    async fn list_environments(
        &self,
        _acct: &Account,
    ) -> Result<Vec<EnvironmentRef>, ServiceError> {
        let Some(org) = &self.organization else {
            return Err(unsupported(
                ServiceId::Claude,
                "list environments",
                "the account's organization uuid is not known",
            ));
        };
        let environments = self.client.list_environments(org).await.map_err(service_error)?;
        Ok(environments
            .into_iter()
            .map(|e| EnvironmentRef {
                id: e.id,
                name: e.name,
            })
            .collect())
    }

    async fn apply_environment(
        &self,
        _acct: &Account,
        _rendered: &RenderedEnvironment,
        _current: Option<&Binding>,
    ) -> Result<Binding, ServiceError> {
        Err(unsupported(
            ServiceId::Claude,
            "apply an environment",
            "whether the environment API takes a setup script is a CENV-M0 probe, and editing goes through the browser route of CLD-M15",
        ))
    }

    async fn launch(
        &self,
        _acct: &Account,
        _env: &Binding,
        _task: &TaskSpec,
    ) -> Result<SessionRef, ServiceError> {
        Err(unsupported(
            ServiceId::Claude,
            "launch",
            "Claude Code sessions are launched by `ah cloud launch` (claude --cloud in a pty, CLD-AREQ7)",
        ))
    }

    async fn poll(
        &self,
        s: &SessionRef,
        since: Cursor,
    ) -> Result<(Vec<ServiceEvent>, Cursor), ServiceError> {
        let after = cursor_seq(&since);
        let session = self.client.get_session(&s.session_id).await.map_err(service_error)?;
        let events = self.client.events_since(&s.session_id, after).await.map_err(service_error)?;
        let newest = events.iter().filter_map(|e| e.sequence_num).max().or(after);
        let derived = derive_state(&session, &EventFacts::from_events(&events));
        let detail = [
            session.status.as_deref(),
            session.worker_status.as_deref(),
            derived.state_detail.as_deref(),
        ]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(" / ");
        Ok((
            vec![ServiceEvent {
                state: derived.state,
                detail,
                at_ms: None,
            }],
            Cursor(newest.map(|n| n.to_string())),
        ))
    }

    async fn send(&self, s: &SessionRef, msg: &UserMessage) -> Result<(), ServiceError> {
        self.client
            .send_user_message(&s.session_id, &msg.0)
            .await
            .map(|_| ())
            .map_err(service_error)
    }

    async fn answer(
        &self,
        s: &SessionRef,
        req: &PendingRequest,
        a: Answer,
    ) -> Result<(), ServiceError> {
        let answer = match a {
            Answer::Allow => ApprovalAnswer::Allow {
                input: req.input.clone().unwrap_or(serde_json::Value::Null),
            },
            Answer::Deny => ApprovalAnswer::Deny {
                message: "Denied through Agent Harbor.".to_string(),
            },
        };
        self.client
            .post_control_response(&s.session_id, &req.request_id, &answer)
            .await
            .map(|_| ())
            .map_err(service_error)
    }

    async fn result(&self, s: &SessionRef) -> Result<TaskResult, ServiceError> {
        let session = self.client.get_session(&s.session_id).await.map_err(service_error)?;
        let branches = session.external_metadata.branches();
        Ok(match branches.into_iter().next() {
            Some(branch) => TaskResult::Branch { repo: None, branch },
            None => TaskResult::None,
        })
    }
}
