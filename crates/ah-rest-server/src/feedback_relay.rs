// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Feedback relay across a provider-native hand-off.
//!
//! `specs/Communication-Channels.md` § "Channel Symmetry" → "Hand-off to
//! another Agent Harbor server". A provider-native image launch can hand a task
//! to another *full* Agent Harbor server (the server running inside a launched
//! devcontainer or VM): this server creates the task there over REST and the
//! agent runs against that server. A feedback request the agent raises lands on
//! the remote server, which does not have the channels the user started from —
//! not the tenant's connected chat bots, and not the feeds the user's launcher
//! and tray poll. Delivered there, the question would reach nobody.
//!
//! The originating server owns the task and its channels, so it relays:
//!
//! 1. The hand-off forwards the task's recorded origin to the remote task
//!    (`CreateTaskRequest.origin`), so the remote task records where the work
//!    came from instead of defaulting to `rest_api`.
//! 2. While the hand-off is monitored, [`HandoffFeedbackRelay::sync`] reads the
//!    remote task's requests and **mirrors** each pending one onto the local
//!    task: a local request with the same question, options, attachments and
//!    content directory, recording the remote request it stands for
//!    ([`RelayedFeedback`], `feedback_requests.relayed_from`). The mirror is
//!    delivered like any request raised here — on the task's origin channel,
//!    served in full or announced, with a link to this server.
//! 3. An answer given on the mirror is forwarded to the remote request before it
//!    is recorded here (`TaskController::respond_to_relayed_feedback`), so the
//!    agent receives it; content the mirror references is read from the remote
//!    request (`TaskController::read_relayed_feedback_content`).
//! 4. A remote request that stops being pending without an answer from here
//!    (withdrawn or expired by the agent, or answered on the remote server
//!    directly) settles the mirror: its answer is recorded, or the mirror is
//!    withdrawn and its delivery retracted, so no channel keeps showing a
//!    question nobody is waiting on.
//!
//! The originating server pulls, rather than the remote server pushing,
//! because only the originating server is known to reach the other: it already
//! holds the access point and credentials it created the remote task with,
//! while the remote server (behind an SSH tunnel for a local VM) may have no
//! route back.

use crate::error::{ServerError, ServerResult};
use crate::executor::RemoteRestTaskDispatcher;
use crate::feedback_channels::{self, FeedbackDeliveryContext};
use ah_local_db::{CreateFeedbackRequestParams, FeedbackRequestRecord, TenantContext};
use ah_rest_api_contract::{FeedbackResponse, FeedbackStatus, feedback_surface_needs};
use serde::{Deserialize, Serialize};

/// The remote request a mirrored feedback request stands for.
///
/// Recorded on the mirror as `feedback_requests.relayed_from`. Only the server
/// writes it, from the hand-off it performed; it is never read from a client.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RelayedFeedback {
    /// REST base URL of the server the task was handed off to.
    #[serde(rename = "targetRestUrl")]
    pub target_rest_url: String,
    /// The task's id on that server.
    #[serde(rename = "remoteTaskId")]
    pub remote_task_id: String,
    /// The feedback request's id on that server.
    #[serde(rename = "remoteFeedbackId")]
    pub remote_feedback_id: String,
}

impl RelayedFeedback {
    /// The mirror's unique relay key: the three identifiers as a JSON array,
    /// so no value can contain a delimiter that makes two keys collide.
    pub fn relay_key(&self) -> String {
        serde_json::json!([
            self.target_rest_url,
            self.remote_task_id,
            self.remote_feedback_id
        ])
        .to_string()
    }

    /// The relay a stored request mirrors, if it is a mirror.
    pub fn of_record(record: &FeedbackRequestRecord) -> Option<Self> {
        record
            .relayed_from
            .as_ref()
            .and_then(|value| serde_json::from_value(value.clone()).ok())
    }
}

/// Why a call to the hand-off target's feedback API failed.
#[derive(Debug, thiserror::Error)]
pub enum RemoteFeedbackError {
    /// The remote server answered and refused the call.
    #[error("the hand-off target refused the call (HTTP {status}): {detail}")]
    Refused { status: u16, detail: String },
    /// The remote server could not be reached or answered unintelligibly.
    #[error("the hand-off target could not be reached: {0}")]
    Unavailable(String),
}

impl RemoteFeedbackError {
    /// Classify a REST client failure.
    pub fn from_rest_client(error: ah_rest_client::RestClientError) -> Self {
        match error {
            ah_rest_client::RestClientError::ServerError { status, details } => Self::Refused {
                status: status.as_u16(),
                detail: details.detail,
            },
            other => Self::Unavailable(other.to_string()),
        }
    }

    /// The error this server answers its own caller with. A refusal keeps its
    /// meaning (an answer the remote request no longer accepts is still a
    /// conflict); anything else means the request cannot be served right now.
    pub fn into_server_error(self) -> ServerError {
        match self {
            Self::Refused {
                status: 409,
                detail,
            }
            | Self::Refused {
                status: 410,
                detail,
            } => ServerError::Conflict(format!(
                "the relayed feedback request refused the answer: {detail}"
            )),
            Self::Refused {
                status: 400 | 422,
                detail,
            } => ServerError::BadRequest(format!(
                "the relayed feedback request refused the answer: {detail}"
            )),
            Self::Refused {
                status: 404,
                detail,
            } => ServerError::Conflict(format!(
                "the relayed feedback request no longer exists on the server running the task: {detail}"
            )),
            other => ServerError::ServiceUnavailable(other.to_string()),
        }
    }
}

/// What one [`HandoffFeedbackRelay::sync`] pass changed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RelaySyncReport {
    /// Remote requests newly mirrored onto the local task.
    pub mirrored: usize,
    /// Mirrors settled because their remote request stopped being pending.
    pub settled: usize,
}

/// Mirrors a handed-off task's feedback requests onto the originating task and
/// delivers them on its origin channel.
#[derive(Clone)]
pub struct HandoffFeedbackRelay {
    ctx: FeedbackDeliveryContext,
}

impl HandoffFeedbackRelay {
    /// A relay that delivers through `ctx`, exactly as a request handler would.
    pub fn new(ctx: FeedbackDeliveryContext) -> Self {
        Self { ctx }
    }

    /// One relay pass for the hand-off `source_session_id` (a session of
    /// `source_task_id`) made to `remote_task_id` on `target_rest_url`.
    ///
    /// Idempotent: a remote request is mirrored at most once (the relay key is
    /// unique), and settling only moves a mirror that is still pending. A
    /// failure on one request is reported after the others were processed, so
    /// one malformed request cannot starve the rest of the task's questions.
    pub async fn sync(
        &self,
        dispatcher: &dyn RemoteRestTaskDispatcher,
        tenant: &TenantContext,
        source_task_id: &str,
        source_session_id: &str,
        target_rest_url: &str,
        remote_task_id: &str,
    ) -> anyhow::Result<RelaySyncReport> {
        let remote = dispatcher.list_task_feedback(target_rest_url, remote_task_id).await.map_err(
            |error| anyhow::anyhow!("list feedback of remote task {remote_task_id}: {error}"),
        )?;
        let mut report = RelaySyncReport::default();
        let mut failures = Vec::new();
        for item in &remote {
            let relayed = RelayedFeedback {
                target_rest_url: target_rest_url.to_string(),
                remote_task_id: remote_task_id.to_string(),
                remote_feedback_id: item.id.clone(),
            };
            match self.sync_one(tenant, source_task_id, source_session_id, &relayed, item).await {
                Ok(Change::Mirrored) => report.mirrored += 1,
                Ok(Change::Settled) => report.settled += 1,
                Ok(Change::None) => {}
                Err(error) => failures.push(format!("remote request {}: {error}", item.id)),
            }
        }
        if !failures.is_empty() {
            anyhow::bail!(
                "relayed {} and settled {} feedback request(s) of remote task {remote_task_id}, \
                 but {} failed: {}",
                report.mirrored,
                report.settled,
                failures.len(),
                failures.join("; ")
            );
        }
        Ok(report)
    }

    async fn sync_one(
        &self,
        tenant: &TenantContext,
        source_task_id: &str,
        source_session_id: &str,
        relayed: &RelayedFeedback,
        remote: &FeedbackResponse,
    ) -> ServerResult<Change> {
        let store = self.ctx.feedback_store(tenant);
        let key = relayed.relay_key();
        let mirror = store.find_by_relay_key(&key).await?;
        match (mirror, remote.status) {
            (None, FeedbackStatus::Pending) => {
                self.mirror(
                    tenant,
                    source_task_id,
                    source_session_id,
                    relayed,
                    &key,
                    remote,
                )
                .await
            }
            // Never mirrored and already over: nobody needs to be asked.
            (None, _) => Ok(Change::None),
            (Some(mirror), status) if mirror.is_pending() && status != FeedbackStatus::Pending => {
                self.settle(tenant, mirror, remote).await?;
                Ok(Change::Settled)
            }
            // Still waiting on both sides: the agent may have changed the
            // remote request's tags since, which the mirror carries
            // (`specs/Agent-Feedback.md` § Tags: tags change at any time).
            (Some(mirror), FeedbackStatus::Pending) if mirror.is_pending() => {
                let tags = ah_rest_api_contract::sanitize_remote_tags(&remote.tags);
                if tags != mirror.tags {
                    store.update_tags(mirror.id, |_| Ok(tags)).await?;
                }
                Ok(Change::None)
            }
            (Some(_), _) => Ok(Change::None),
        }
    }

    async fn mirror(
        &self,
        tenant: &TenantContext,
        source_task_id: &str,
        source_session_id: &str,
        relayed: &RelayedFeedback,
        key: &str,
        remote: &FeedbackResponse,
    ) -> ServerResult<Change> {
        // The local task's origin, not the remote request's: the local task is
        // the one the user started, and its origin is the channel they are on.
        let origin =
            feedback_channels::resolve_feedback_origin(&self.ctx, tenant, source_task_id, None)
                .await?;
        let encode = |value: serde_json::Result<serde_json::Value>, what: &str| {
            value.map_err(|error| {
                ServerError::Internal(format!("failed to encode relayed {what}: {error}"))
            })
        };
        let params = CreateFeedbackRequestParams {
            task_id: source_task_id.to_string(),
            feedback_type: crate::handlers::feedback::contract_to_db_feedback_type(
                &remote.feedback_type,
            ),
            question: remote.question.clone(),
            options: remote
                .options
                .as_ref()
                .map(|options| encode(serde_json::to_value(options), "options"))
                .transpose()?,
            // The mirror keeps the related questions, so the answer given here
            // is checked against the same requirements before it is relayed.
            questions: remote
                .questions
                .as_ref()
                .map(|questions| encode(serde_json::to_value(questions), "questions"))
                .transpose()?,
            attachments: remote
                .attachments
                .as_ref()
                .map(|attachments| encode(serde_json::to_value(attachments), "attachments"))
                .transpose()?,
            context: remote.context.clone(),
            // Every feedback request names its session, so it is an inbox
            // item of that session (`specs/REST-Service/API.md` § "Create a
            // feedback request"). The agent that asked runs on the other
            // server; here it is the session that handed the task off, which
            // stands for that agent on this server. The answer still goes to
            // the agent through the relay: a relayed request is answered by
            // forwarding before its session is considered
            // (`handlers::feedback::respond_to_feedback`).
            session_id: Some(source_session_id.to_string()),
            content_dir: remote.content_dir.clone(),
            timeout: remote.timeout.clone(),
            expires_at: remote.expires_at.clone(),
            origin: Some(encode(serde_json::to_value(&origin), "origin")?),
        };
        let relayed_json = encode(serde_json::to_value(relayed), "source")?;
        let store = self.ctx.feedback_store(tenant);
        // The remote request's tags, cleaned as every remote tag is: the
        // target server may not enforce this server's rules.
        let tags = ah_rest_api_contract::sanitize_remote_tags(&remote.tags);
        let record = match store.create_relayed(&params, &relayed_json, key, &tags).await {
            Ok(record) => record,
            Err(error) => {
                // A concurrent pass (a restarted monitor) may have won the
                // unique relay key; that mirror is the one to keep.
                if store.find_by_relay_key(key).await?.is_some() {
                    return Ok(Change::None);
                }
                return Err(error.into());
            }
        };
        let needs = feedback_surface_needs(
            remote.feedback_type,
            remote.attachments.as_deref(),
            remote.options.as_deref(),
            remote.content_dir.as_deref(),
        );
        feedback_channels::deliver(&self.ctx, tenant, &record, &origin, needs).await?;
        Ok(Change::Mirrored)
    }

    async fn settle(
        &self,
        tenant: &TenantContext,
        mirror: FeedbackRequestRecord,
        remote: &FeedbackResponse,
    ) -> ServerResult<()> {
        let store = self.ctx.feedback_store(tenant);
        if remote.status == FeedbackStatus::Answered {
            // Answered on the remote server itself: the mirror carries that
            // answer, so this server's surfaces stop asking.
            store
                .respond(
                    mirror.id,
                    remote.response.clone().unwrap_or(serde_json::Value::Null),
                    remote.comment.clone(),
                    None,
                )
                .await?;
            return Ok(());
        }
        // Withdrawn or expired: the agent no longer waits for an answer, so the
        // question comes off whichever channel carried it, as a local
        // withdrawal does.
        feedback_channels::withdraw(&self.ctx, tenant, mirror).await?;
        Ok(())
    }
}

enum Change {
    None,
    Mirrored,
    Settled,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[serial_test::parallel(env)]
    fn relay_keys_cannot_collide_through_delimiters() {
        let a = RelayedFeedback {
            target_rest_url: "http://a".to_string(),
            remote_task_id: "t,1".to_string(),
            remote_feedback_id: "2".to_string(),
        };
        let b = RelayedFeedback {
            target_rest_url: "http://a".to_string(),
            remote_task_id: "t".to_string(),
            remote_feedback_id: "1,2".to_string(),
        };
        assert_ne!(a.relay_key(), b.relay_key());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn refusals_keep_their_meaning_for_the_caller() {
        let conflict = RemoteFeedbackError::Refused {
            status: 409,
            detail: "already answered".to_string(),
        };
        assert!(matches!(
            conflict.into_server_error(),
            ServerError::Conflict(_)
        ));
        let down = RemoteFeedbackError::Unavailable("connection refused".to_string());
        assert!(matches!(
            down.into_server_error(),
            ServerError::ServiceUnavailable(_)
        ));
    }
}
