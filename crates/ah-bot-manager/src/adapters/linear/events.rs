// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Linear webhook envelope parser.
//!
//! Linear publishes `AppUserNotification` events whose `action` field
//! distinguishes the addressing kind:
//!
//! - `issueMention` — the bot was @-mentioned in a comment body.
//! - `issueAssignedToYou` — the bot was assigned to an issue.
//! - `issueNewComment` — a new comment arrived on an issue the bot
//!   is subscribed to (Linear delivers this only when the bot is
//!   already participating, so it counts as addressed).
//!
//! All three flavours invoke the agent — Linear is the canonical
//! EventDriven adapter and the classifier short-circuits to `Invoke`
//! on every inbound here.

use serde_json::Value;

/// Parsed Linear webhook event.  Carries every field the dispatcher
/// needs to fetch the thread + post a reply.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedLinearEvent {
    /// Linear workspace UUID (`organizationId`).
    pub organization_id: String,
    /// Issue UUID (`notification.issueId` or `notification.issue.id`).
    pub issue_id: String,
    /// Display-friendly identifier (e.g. `"ENG-123"`).
    pub issue_identifier: String,
    /// Team UUID — Linear's team is the binding granularity per
    /// `chat_project_bindings.platform_project_id`.  M2 added this
    /// so the Flow A `/connect <token>` handler can bind the team
    /// inferred from the triggering issue.  Pulled from
    /// `notification.issue.team.id` when present; falls back to
    /// `notification.issue.teamId`.
    pub team_id: String,
    /// Triggering comment UUID, when the event carries one.
    pub comment_id: Option<String>,
    /// Triggering comment body, when the event carries one.
    pub comment_body: Option<String>,
    /// Parent comment id, for threaded replies inside an existing
    /// comment tree.
    pub comment_parent_id: Option<String>,
    /// Actor UUID (the user who triggered the notification).
    pub actor_id: String,
    /// Actor display name.
    pub actor_name: String,
    /// Linear action discriminator (`"issueMention"`, etc.).
    pub action: String,
    /// Webhook UUID — Linear's idempotency key.  Pulled from the body
    /// (`webhookId`), not a header.
    pub webhook_id: String,
    /// Linear webhook timestamp in Unix milliseconds
    /// (`webhookTimestamp`).
    pub webhook_timestamp: i64,
}

/// Parse an inbound Linear webhook envelope into a
/// [`ParsedLinearEvent`].  Returns `None` for any envelope shape this
/// adapter does not handle.
pub fn parse_inbound(raw: &Value) -> Option<ParsedLinearEvent> {
    let envelope_type = raw.get("type").and_then(Value::as_str).unwrap_or("");
    if envelope_type != "AppUserNotification" {
        return None;
    }
    let action = raw.get("action").and_then(Value::as_str).unwrap_or("").to_string();
    if !matches!(
        action.as_str(),
        "issueMention" | "issueAssignedToYou" | "issueNewComment"
    ) {
        return None;
    }

    let organization_id =
        raw.get("organizationId").and_then(Value::as_str).unwrap_or("").to_string();
    let webhook_id = raw.get("webhookId").and_then(Value::as_str).unwrap_or("").to_string();
    let webhook_timestamp = raw.get("webhookTimestamp").and_then(Value::as_i64).unwrap_or(0);

    let notification = raw.get("notification")?;
    let issue_id = notification
        .get("issueId")
        .and_then(Value::as_str)
        .or_else(|| notification.pointer("/issue/id").and_then(Value::as_str))
        .unwrap_or("")
        .to_string();
    let issue_identifier = notification
        .pointer("/issue/identifier")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let team_id = notification
        .pointer("/issue/team/id")
        .and_then(Value::as_str)
        .or_else(|| notification.pointer("/issue/teamId").and_then(Value::as_str))
        .unwrap_or("")
        .to_string();

    let comment_id = notification
        .get("commentId")
        .and_then(Value::as_str)
        .or_else(|| notification.pointer("/comment/id").and_then(Value::as_str))
        .map(String::from)
        .filter(|s| !s.is_empty());
    let comment_body =
        notification.pointer("/comment/body").and_then(Value::as_str).map(String::from);
    let comment_parent_id = notification
        .pointer("/comment/parentId")
        .and_then(Value::as_str)
        .or_else(|| notification.pointer("/comment/parent/id").and_then(Value::as_str))
        .map(String::from)
        .filter(|s| !s.is_empty());

    let actor_id = notification
        .pointer("/actor/id")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let actor_name = notification
        .pointer("/actor/name")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();

    if issue_id.is_empty() {
        return None;
    }

    Some(ParsedLinearEvent {
        organization_id,
        issue_id,
        issue_identifier,
        team_id,
        comment_id,
        comment_body,
        comment_parent_id,
        actor_id,
        actor_name,
        action,
        webhook_id,
        webhook_timestamp,
    })
}
