// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Parent-only messages over the carried supervisor endpoint. The peer cannot
//! choose a URL, sender, or recipient: those are launch-owned capabilities.
//! The host uses the existing cross-agent handler for policy and delivery.

use crate::agent::command::{HttpMessageDispatcher, MessageArgs, MessageOutcome, SessionContext};
use crate::supervisor_notify::{PROTOCOL_VERSION, SupervisorNotifyResponse, SupervisorNotifyScope};
use serde::{Deserialize, Serialize};

/// A distinct operation tag; malformed issue requests cannot become messages.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MessageOp {
    /// Send a message to this launch's supervising session.
    Message,
}

/// Bounded by the enclosing endpoint's frame limit and read deadline.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ParentMessageRequest {
    /// Must match the endpoint protocol.
    pub protocol: u32,
    /// The message operation.
    pub op: MessageOp,
    /// Repeated only for validation, never used as authority.
    pub sender: String,
    /// Repeated only for validation, never used as authority.
    pub recipient: String,
    /// Agent-authored message, handled by the existing messaging policy.
    pub message: String,
    /// Peer replies remain asynchronous; waiting is refused on this endpoint.
    pub await_reply: bool,
    /// Existing cross-agent policy category.
    pub category: Option<String>,
    /// Existing recipient-side advisory gate.
    pub advisory: bool,
}

impl SupervisorNotifyScope {
    pub(super) async fn answer_message(
        &self,
        request: ParentMessageRequest,
    ) -> SupervisorNotifyResponse {
        let result = self.dispatch_parent_message(request).await;
        match result {
            Ok(outcome) => SupervisorNotifyResponse::MessageDispatched { outcome },
            Err(error) => SupervisorNotifyResponse::Refused {
                reason: error.to_string(),
            },
        }
    }

    /// The fixed recipient of a parent message: the launch's direct parent,
    /// else the notification recipient.
    fn message_recipient(&self) -> &str {
        self.parent_session.as_deref().unwrap_or(&self.recipient_session)
    }

    async fn dispatch_parent_message(
        &self,
        request: ParentMessageRequest,
    ) -> anyhow::Result<MessageOutcome> {
        anyhow::ensure!(
            request.protocol == PROTOCOL_VERSION,
            "unsupported supervisor message protocol"
        );
        anyhow::ensure!(
            request.sender == self.confirming_session,
            "message must use this launch's fixed sender"
        );
        let parent = self.message_recipient();
        anyhow::ensure!(
            request.recipient.strip_prefix("id:").unwrap_or(&request.recipient) == parent,
            "message must use this launch's fixed recipient"
        );
        anyhow::ensure!(
            !request.await_reply,
            "parent replies are asynchronous; omit --await"
        );
        anyhow::ensure!(
            !request.message.trim().is_empty(),
            "parent message is empty"
        );
        let server = self
            .remote_server
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("this launch has no upstream messaging server"))?;
        let ctx = SessionContext {
            session_id: self.confirming_session.clone(),
            executor_id: None,
            remote_server: Some(server.clone()),
        };
        let args = MessageArgs {
            recipient: format!("id:{parent}"),
            message: request.message,
            await_reply: false,
            category: request.category,
            advisory: request.advisory,
        };
        // An unresponsive upstream must not monopolize the serialized endpoint.
        tokio::time::timeout(
            std::time::Duration::from_secs(30),
            args.run_with_dispatcher(&ctx, &HttpMessageDispatcher::new(server.clone())),
        )
        .await
        .map_err(|_| anyhow::anyhow!("parent message dispatch timed out"))?
    }
}

/// Use the carried endpoint, never falling back after a refusal or error.
pub async fn send(
    socket: &std::path::Path,
    args: &MessageArgs,
    ctx: &SessionContext,
) -> anyhow::Result<MessageOutcome> {
    let response = crate::supervisor_notify::request(
        socket,
        &ParentMessageRequest {
            protocol: PROTOCOL_VERSION,
            op: MessageOp::Message,
            sender: ctx.session_id.clone(),
            recipient: args.recipient.clone(),
            message: args.message.clone(),
            await_reply: args.await_reply,
            category: args.category.clone(),
            advisory: args.advisory,
        },
    )
    .await?;
    match response {
        SupervisorNotifyResponse::MessageDispatched { mut outcome } => {
            outcome.note.push_str("; dispatched via this launch's supervisor Unix endpoint");
            Ok(outcome)
        }
        SupervisorNotifyResponse::Refused { reason } => {
            anyhow::bail!("supervisor message refused: {reason}")
        }
        other => anyhow::bail!("unexpected supervisor message response: {other:?}"),
    }
}
