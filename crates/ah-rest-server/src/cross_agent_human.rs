// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Human-recipient delivery for Cross-Agent and Human Messaging (Session-Sharing
//! **M3**).
//!
//! When a cross-agent message resolves to a **person** (a `by_role` /
//! `by_responsibility` recipient), it is delivered on their bound channel via
//! [Notification Routing](../../ah_notification_routing/index.html) — the
//! outbound dual of the inbound External-Conversation-Routing path — and their
//! reply returns into the requesting session as an attributed
//! [`ParticipantKind::ChannelParticipant`] (reusing M2's channel-participant
//! attribution).
//!
//! This module is the **bridge** between the pure directory/policy layer
//! ([`ah_rest_api_contract::cross_agent_messaging`]) and the real
//! `ah-notification-routing` crate:
//!
//! - [`human_message_request`] builds the real [`NewNotification`] the
//!   notification router publishes (and `publish_and_await`s when the send is
//!   `--await`), targeting the resolved person on their org role / user id.
//! - [`human_reply_participant`] maps the person's reply back to the
//!   [`Participant`] the reply is delivered *as* into the requesting session via
//!   the M0 `Session::deliver_as` path.
//!
//! ## What is wired vs. the server-integration seam
//!
//! The notification **model + sinks + await registry are real** (see the tests,
//! which publish through a real `Sink`). Standing up the DB-backed
//! `BasicNotificationRouter` inside the per-session cross-agent handler — so the
//! publish + `publish_and_await` run against the persistent store — is the
//! server-integration seam this bridge feeds; the reply-return path is already
//! fully real via `Session::deliver_as`.

use ah_notification_routing::model::{
    ContentFormat, NewNotification, NotificationKind, NotificationPayload, NotificationRecipient,
    NotificationSource, Urgency,
};
use ah_rest_api_contract::cross_agent_messaging::{
    ResolvedRecipient, ResolvedTarget, human_reply_sender,
};
use ah_rest_api_contract::{Participant, ParticipantTrust};

/// The tenant a cross-agent human notification is scoped to. In the OSS server
/// this is the single-tenant identity; the hosted platform supplies the real
/// tenant id.
pub const DEFAULT_TENANT: &str = "default";

/// Build the Notification-Routing publish request for a cross-agent message to a
/// **human** recipient. Targets the person by org role (fan-out, first-to-respond
/// wins) when the resolution carried a role, else by their AH user id. The
/// requester's message rides in the payload body; `correlation_id` ties the
/// person's reply back to the parked request.
///
/// Returns `None` when the resolved recipient is not a human (an agent recipient
/// takes the `Session::deliver_as` path instead).
pub fn human_message_request(
    from_session: &str,
    from_display: &str,
    recipient: &ResolvedRecipient,
    body: &str,
    correlation_id: &str,
) -> Option<NewNotification> {
    let (ah_user_id, role) = match &recipient.target {
        ResolvedTarget::Human {
            ah_user_id, role, ..
        } => (ah_user_id.clone(), role.clone()),
        ResolvedTarget::AgentSession { .. } => return None,
    };

    // Prefer role-based fan-out (the escalation chain's first reachable person
    // wins), else address the specific user.
    let notif_recipient = match role {
        Some(role) => NotificationRecipient::Role {
            tenant_id: DEFAULT_TENANT.to_string(),
            role,
        },
        None => NotificationRecipient::User(ah_user_id),
    };

    Some(NewNotification {
        recipient: notif_recipient,
        kind: NotificationKind::FeedbackRequest,
        urgency: Urgency::Medium,
        source: NotificationSource::Automation {
            session_id: from_session.to_string(),
            script: "cross_agent_message".to_string(),
        },
        payload: NotificationPayload {
            title: format!("Message from {from_display}"),
            body: Some(body.to_string()),
            body_format: ContentFormat::Text,
            attachments: vec![],
            extras: serde_json::json!({
                "cross_agent": true,
                "from_session": from_session,
                "from_display": from_display,
            }),
        },
        expect_response: true,
        response_schema: None,
        expires_at: None,
        correlation_id: Some(correlation_id.to_string()),
        idempotency_key: None,
    })
}

/// Map a human recipient's reply to the [`Participant`] it is delivered *as* into
/// the requesting session — an attributed [`ParticipantKind::ChannelParticipant`]
/// on the channel the reply came back on. A reply under the person's org role is
/// `Trusted` (their words carry their role's authority), per
/// `Cross-Agent-Messaging.md` §"Trust framing".
pub fn human_reply_participant(recipient: &ResolvedRecipient, reply_body: &str) -> Participant {
    let _ = reply_body; // body is delivered separately; participant is the sender identity
    match &recipient.target {
        ResolvedTarget::Human {
            ah_user_id,
            channel,
            ..
        } => human_reply_sender(
            Some(ah_user_id.clone()),
            &recipient.display_name,
            channel.clone(),
            ParticipantTrust::Trusted,
        ),
        // Not a human — fall back to an untrusted channel participant so a
        // mis-routed reply is never treated as trusted instructions.
        ResolvedTarget::AgentSession { .. } => human_reply_sender(
            None,
            &recipient.display_name,
            None,
            ParticipantTrust::Untrusted,
        ),
    }
}
