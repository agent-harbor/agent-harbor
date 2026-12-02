// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The [`ChatSessionSink`] — A.4 sink that delivers a notification into
//! the recipient's active manager-agent chat session as an injected
//! inbound message.
//!
//! ## How it works (high level)
//!
//! 1. Resolve the recipient → `(org_id, user_id)`.
//! 2. Ask the configured [`ChatSessionDispatch`] for the user's active
//!    manager-agent chat session.  If none is available, return
//!    [`SinkError::Unavailable`] so the router falls through to the next
//!    sink in the chain (typically the WebUI inbox).
//! 3. Render the notification per its [`NotificationKind`] into a
//!    markdown body + an optional response-affordance hint, package
//!    them into an [`InjectedMessage`], and ask the dispatch to inject
//!    it.
//! 4. On success, return a receipt whose `external_ref` round-trips the
//!    underlying [`MessageRef`] so `retract` can address the same
//!    message later.
//!
//! ## Rendering
//!
//! Different notification kinds want different chat-message shapes; see
//! the per-variant rules in [`render_message`].  All rendering produces
//! markdown — the dispatch layer is free to translate that into the
//! transport's native rich-text format (Slack `mrkdwn`, plain text,
//! etc.) but the canonical body the sink produces is markdown.
//!
//! ## Retraction
//!
//! The sink's `retract` parses the receipt's `external_ref` (an opaque
//! `MessageRef`) back into a typed reference and forwards the call to
//! the dispatch.  Dispatch implementations that lack edit-message
//! semantics return `Ok(())` and the parent notification's superseded
//! state drives the UI fade.

use super::chat_session_dispatch::{
    ChatSessionDispatch, DispatchError, InjectedMessage, MessageRef,
};
use crate::model::{
    ContentFormat, Delivery, DeliveryReceipt, Notification, NotificationKind,
    NotificationRecipient, SinkCapabilities, SinkKind,
};
use crate::sink::{Sink, SinkError};
use async_trait::async_trait;
use std::sync::Arc;

/// Canonical sink id used across the registry, the routes table, and
/// `notification_deliveries.sink_id`.  Single instance per server.
pub const CHAT_SESSION_SINK_ID: &str = "chat_session";

/// Marker the sink uses to package the typed `MessageRef` into the
/// receipt's stringly-typed `external_ref` column.  Format:
/// `"chat_session:{session_id}:{message_id}"`.
const EXTERNAL_REF_PREFIX: &str = "chat_session:";

/// Sink that injects notifications into the recipient's active manager-
/// agent chat session.
pub struct ChatSessionSink {
    dispatch: Arc<dyn ChatSessionDispatch>,
}

impl ChatSessionSink {
    /// Build a sink against the supplied dispatch.  Production wiring
    /// passes a [`ProductionChatSessionDispatch`]; tests pass a
    /// `TestChatSessionDispatch`.
    ///
    /// [`ProductionChatSessionDispatch`]:
    ///   crate::sinks::chat_session_dispatch::ProductionChatSessionDispatch
    pub fn new(dispatch: Arc<dyn ChatSessionDispatch>) -> Self {
        Self { dispatch }
    }
}

#[async_trait]
impl Sink for ChatSessionSink {
    fn sink_id(&self) -> &str {
        CHAT_SESSION_SINK_ID
    }

    fn sink_kind(&self) -> SinkKind {
        SinkKind::ChatSession
    }

    fn capabilities(&self) -> SinkCapabilities {
        SinkCapabilities {
            supports_rich_content: true,
            // The chat transport carries markdown text; binary
            // attachments would need a separate upload step that A.4
            // does not implement.
            supports_attachments: false,
            // The user replies via the chat session, so a response is
            // collected in-place.
            supports_interactive_response: true,
            // Edit semantics depend on the dispatch implementation.
            // The default `ProductionChatSessionDispatch` returns
            // `Ok(())` from `retract_message`, so from the sink's
            // perspective retraction is best-effort.  We advertise
            // `true` here so route operators can rely on the sink at
            // least attempting a retract; the dispatch surfaces the
            // actual no-op when it can't.
            supports_retraction: true,
            max_payload_bytes: None,
            content_formats: vec![ContentFormat::Text, ContentFormat::Markdown],
        }
    }

    async fn deliver(
        &self,
        notif: &Notification,
        delivery: &Delivery,
        _sink_config: &serde_json::Value,
    ) -> Result<DeliveryReceipt, SinkError> {
        // `sink_config` is ignored — the chat-session sink resolves the
        // active session via the dispatch (no per-route knobs at the
        // sink layer for A.6).
        //
        // 1. Resolve the recipient to (org_id, user_id).  The chat-
        //    session sink only supports User-style recipients — Role
        //    and Service recipients have no natural "active session"
        //    mapping, so we treat them as not-applicable and return
        //    `Unavailable` so the router falls through to the next
        //    sink in the chain.
        let user_id = match &notif.recipient {
            NotificationRecipient::User(id) => id.clone(),
            NotificationRecipient::Role { .. }
            | NotificationRecipient::Service { .. }
            | NotificationRecipient::Session { .. } => {
                return Err(SinkError::Unavailable(
                    "chat_session sink only applies to user-style recipients; \
                     role / service recipients route via other sinks"
                        .to_string(),
                ));
            }
        };

        // 2. Look up the active session.  `Ok(None)` means the user has
        //    no active manager-agent chat session right now; surface
        //    that as `Unavailable` so the router moves on to the next
        //    sink.
        let session = match self.dispatch.active_session(&notif.org_id, &user_id).await {
            Ok(Some(session)) => session,
            Ok(None) => {
                return Err(SinkError::Unavailable(format!(
                    "no active manager-agent chat session for tenant={} user={}",
                    notif.org_id, user_id
                )));
            }
            Err(DispatchError::Unavailable(msg)) => {
                return Err(SinkError::Unavailable(msg));
            }
            Err(DispatchError::Rejected(msg)) => {
                return Err(SinkError::Rejected(msg));
            }
            Err(DispatchError::Internal(msg)) => {
                return Err(SinkError::Internal(msg));
            }
        };

        // 3. Render the message and inject.
        let (rendered_body, response_hint) = render_message(notif);
        let injected = InjectedMessage {
            rendered_body,
            kind: notif.kind,
            notification_id: notif.id.to_string(),
            delivery_id: delivery.id.to_string(),
            response_hint,
        };

        let message_ref = self
            .dispatch
            .inject_message(&session, injected)
            .await
            .map_err(map_dispatch_error)?;

        // 4. Encode the MessageRef into the receipt's external_ref so
        //    retract can address the same message later.
        Ok(DeliveryReceipt {
            external_ref: Some(encode_external_ref(&message_ref)),
            ..DeliveryReceipt::default()
        })
    }

    async fn retract(&self, delivery: &Delivery) -> Result<(), SinkError> {
        // Try to decode the prior MessageRef from the delivery's
        // external_ref.  If decoding fails — older deliveries that
        // predate the sink, or hand-written rows — we treat retraction
        // as a no-op and rely on the parent notification's superseded
        // state for the UI fade.
        let Some(ref_str) = delivery.external_ref.as_deref() else {
            return Ok(());
        };
        let Some(message_ref) = decode_external_ref(ref_str) else {
            tracing::debug!(
                external_ref = ref_str,
                "chat_session retract: external_ref doesn't look like one of \
                 ours; treating retraction as a no-op",
            );
            return Ok(());
        };
        match self.dispatch.retract_message(&message_ref).await {
            Ok(()) => Ok(()),
            Err(err) => Err(map_dispatch_error(err)),
        }
    }

    async fn is_available(&self) -> bool {
        self.dispatch.is_available().await
    }
}

/// Map a [`DispatchError`] into a [`SinkError`].
fn map_dispatch_error(err: DispatchError) -> SinkError {
    match err {
        DispatchError::Unavailable(m) => SinkError::Unavailable(m),
        DispatchError::Rejected(m) => SinkError::Rejected(m),
        DispatchError::Internal(m) => SinkError::Internal(m),
    }
}

/// Encode a [`MessageRef`] into the `external_ref` column.  Format:
/// `chat_session:{session_id}:{message_id}`.
fn encode_external_ref(m: &MessageRef) -> String {
    // We intentionally pick `:` as the separator and document the
    // expectation that session_id is a UUID (UUIDs contain no `:`),
    // matching every other in-tree session id.
    format!("{EXTERNAL_REF_PREFIX}{}:{}", m.session_id, m.message_id)
}

/// Decode the inverse of [`encode_external_ref`].  Returns `None` when
/// `s` doesn't match the expected shape.
fn decode_external_ref(s: &str) -> Option<MessageRef> {
    let rest = s.strip_prefix(EXTERNAL_REF_PREFIX)?;
    let (session_id, message_id) = rest.split_once(':')?;
    if session_id.is_empty() || message_id.is_empty() {
        return None;
    }
    Some(MessageRef {
        session_id: session_id.to_string(),
        message_id: message_id.to_string(),
    })
}

/// Render a notification into `(rendered_body, response_hint)` per the
/// per-kind shape rules.  Markdown-only output.
fn render_message(notif: &Notification) -> (String, Option<String>) {
    let title = notif.payload.title.trim();
    let body = notif.payload.body.as_deref().unwrap_or("").trim();
    match notif.kind {
        NotificationKind::DraftApproval => render_draft_approval(notif),
        NotificationKind::AutomationTwoFactor
        | NotificationKind::AutomationCaptcha
        | NotificationKind::AutomationLoginExpired => render_automation_handoff(notif, title, body),
        _ => render_default(notif, title, body),
    }
}

/// Default rendering: `**Title**\n\nbody`.
fn render_default(_notif: &Notification, title: &str, body: &str) -> (String, Option<String>) {
    let mut out = String::new();
    if !title.is_empty() {
        out.push_str("**");
        out.push_str(title);
        out.push_str("**");
    }
    if !body.is_empty() {
        if !out.is_empty() {
            out.push_str("\n\n");
        }
        out.push_str(body);
    }
    (out, None)
}

/// Draft-approval rendering: title + draft body in a fenced code block +
/// target context + response affordance hint.
fn render_draft_approval(notif: &Notification) -> (String, Option<String>) {
    let title = notif.payload.title.trim();
    let body = notif.payload.body.as_deref().unwrap_or("").trim();
    let mut out = String::new();
    if !title.is_empty() {
        out.push_str("**");
        out.push_str(title);
        out.push_str("**");
    } else {
        out.push_str("**Draft Approval**");
    }
    if !body.is_empty() {
        out.push_str("\n\n");
        out.push_str(body);
    }

    // Pull the draft body + target reference from extras.
    let extras = &notif.payload.extras;
    if let Some(draft) = extras.get("draft") {
        if let Some(draft_body) = draft.get("body").and_then(|v| v.as_str()) {
            out.push_str("\n\n**Draft:**\n```\n");
            out.push_str(draft_body);
            out.push_str("\n```");
        }
        if let Some(target) = draft.get("target_reference") {
            // Pretty-print the target reference as inline JSON; chat
            // surfaces can render this however they like.
            let pretty = serde_json::to_string(target).unwrap_or_else(|_| target.to_string());
            out.push_str("\n\n**Target:** `");
            out.push_str(&pretty);
            out.push('`');
        }
    }

    let hint =
        "Respond with `approve`, `reject`, or `edit <text>` to drive the approval state machine."
            .to_string();
    out.push_str("\n\n_");
    out.push_str(&hint);
    out.push('_');
    (out, Some(hint))
}

/// Automation handoff rendering: title + body + clickable handoff URL.
fn render_automation_handoff(
    notif: &Notification,
    title: &str,
    body: &str,
) -> (String, Option<String>) {
    let mut out = String::new();
    if !title.is_empty() {
        out.push_str("**");
        out.push_str(title);
        out.push_str("**");
    }
    if !body.is_empty() {
        if !out.is_empty() {
            out.push_str("\n\n");
        }
        out.push_str(body);
    }
    // A person-answered request reaches this sink with its link redacted
    // (`crate::person_answer::notification_for_sink`): the chat is an
    // agent's, so it points to the inbox instead.
    if let Some(url) = crate::person_answer::deliverable_handoff_url(notif) {
        out.push_str("\n\nOpen the visual handoff to continue: ");
        out.push_str(&format!("[{url}]({url})"));
    } else if crate::person_answer::requires_person_answer(notif) {
        out.push_str("\n\n");
        out.push_str(crate::person_answer::INBOX_ONLY_HINT);
    }
    let hint_text = match notif.kind {
        NotificationKind::AutomationTwoFactor => {
            "Paste the 2FA code into the visual handoff, or reply here with the code."
        }
        NotificationKind::AutomationCaptcha => {
            "Solve the CAPTCHA in the visual handoff to resume the automation."
        }
        NotificationKind::AutomationLoginExpired => {
            "Re-authenticate in the visual handoff to resume the automation."
        }
        _ => return (out, None),
    };
    out.push_str("\n\n_");
    out.push_str(hint_text);
    out.push('_');
    (out, Some(hint_text.to_string()))
}

// Allow ActiveSession to be re-exported via the sink module for ergonomic
// imports in dependents.
pub use super::chat_session_dispatch::ActiveSession as ChatSessionActiveSession;

// ============================================================================
// Tests — narrow unit tests live here; the deep integration test lives in
// `crates/ah-rest-server/tests/notification_chat_session_sink.rs`.
// ============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{
        ContentFormat, DeliveryState, NotificationKind, NotificationPayload, NotificationRecipient,
        NotificationSource, NotificationState, Urgency,
    };
    use crate::sinks::chat_session_dispatch::ActiveSession;
    use crate::sinks::chat_session_test_dispatch::TestChatSessionDispatch;
    use chrono::Utc;
    use uuid::Uuid;

    fn sample_notification(kind: NotificationKind, extras: serde_json::Value) -> Notification {
        Notification {
            id: Uuid::now_v7(),
            org_id: "tenant-1".to_string(),
            recipient: NotificationRecipient::User("user-1".to_string()),
            kind,
            urgency: Urgency::Medium,
            source: NotificationSource::Infrastructure {
                component: "test".to_string(),
            },
            trust: crate::model::Trust::Substrate,
            payload: NotificationPayload {
                title: "Hello".to_string(),
                body: Some("world".to_string()),
                body_format: ContentFormat::Text,
                attachments: vec![],
                extras,
            },
            expect_response: false,
            response_schema: None,
            state: NotificationState::Pending,
            created_at: Utc::now(),
            expires_at: None,
            completed_at: None,
            correlation_id: None,
            idempotency_key: None,
        }
    }

    fn sample_delivery(notif: &Notification) -> Delivery {
        Delivery {
            id: Uuid::now_v7(),
            notification_id: notif.id,
            sink_id: CHAT_SESSION_SINK_ID.to_string(),
            state: DeliveryState::Pending,
            attempts: 0,
            last_attempt_at: None,
            last_error: None,
            external_ref: None,
            delivered_at: None,
            responded_at: None,
            response_payload: None,
        }
    }

    #[tokio::test]
    async fn deliver_returns_unavailable_when_no_active_session() {
        let dispatch = Arc::new(TestChatSessionDispatch::new());
        let sink = ChatSessionSink::new(dispatch.clone());
        let notif = sample_notification(NotificationKind::General, serde_json::Value::Null);
        let delivery = sample_delivery(&notif);
        let err = sink
            .deliver(&notif, &delivery, &serde_json::Value::Null)
            .await
            .expect_err("should be Unavailable");
        assert!(
            matches!(err, SinkError::Unavailable(_)),
            "got {err:?}, expected Unavailable"
        );
        assert!(
            dispatch.injected().is_empty(),
            "no inject calls should be recorded",
        );
    }

    #[tokio::test]
    async fn deliver_injects_when_active_session_present() {
        let dispatch = Arc::new(TestChatSessionDispatch::new());
        dispatch.set_active_session(
            "tenant-1",
            "user-1",
            Some(ActiveSession {
                session_id: "session-abc".to_string(),
                org_id: "tenant-1".to_string(),
                user_id: "user-1".to_string(),
            }),
        );
        let sink = ChatSessionSink::new(dispatch.clone());
        let notif = sample_notification(NotificationKind::General, serde_json::Value::Null);
        let delivery = sample_delivery(&notif);
        let receipt = sink
            .deliver(&notif, &delivery, &serde_json::Value::Null)
            .await
            .expect("deliver");
        let recorded = dispatch.injected();
        assert_eq!(recorded.len(), 1, "exactly one inject call");
        assert_eq!(recorded[0].notification_id, notif.id.to_string());
        assert_eq!(recorded[0].delivery_id, delivery.id.to_string());
        assert!(
            recorded[0].rendered_body.contains("Hello"),
            "rendered body should carry the title; got {:?}",
            recorded[0].rendered_body,
        );
        assert!(
            recorded[0].rendered_body.contains("world"),
            "rendered body should carry the body; got {:?}",
            recorded[0].rendered_body,
        );
        // external_ref should round-trip through encode / decode.
        let ext = receipt.external_ref.expect("external_ref present");
        let decoded = decode_external_ref(&ext).expect("decode");
        assert_eq!(decoded.session_id, "session-abc");
    }

    #[tokio::test]
    async fn draft_approval_renders_with_code_block_and_hint() {
        let dispatch = Arc::new(TestChatSessionDispatch::new());
        dispatch.set_active_session(
            "tenant-1",
            "user-1",
            Some(ActiveSession {
                session_id: "session-abc".to_string(),
                org_id: "tenant-1".to_string(),
                user_id: "user-1".to_string(),
            }),
        );
        let extras = serde_json::json!({
            "draft": {
                "body": "Hello world",
                "target_reference": {"platform": "x", "user": "@alice"}
            }
        });
        let sink = ChatSessionSink::new(dispatch.clone());
        let notif = sample_notification(NotificationKind::DraftApproval, extras);
        let delivery = sample_delivery(&notif);
        sink.deliver(&notif, &delivery, &serde_json::Value::Null)
            .await
            .expect("deliver");
        let recorded = dispatch.injected();
        assert_eq!(recorded.len(), 1);
        let body = &recorded[0].rendered_body;
        assert!(body.contains("```\nHello world\n```"), "code block: {body}");
        assert!(body.contains("**Target:**"), "target line: {body}");
        assert!(
            body.contains("approve") && body.contains("reject") && body.contains("edit"),
            "response affordance: {body}",
        );
        assert!(
            recorded[0]
                .response_hint
                .as_deref()
                .map(|h| h.contains("approve"))
                .unwrap_or(false),
            "response_hint should carry approve/reject/edit",
        );
    }

    #[tokio::test]
    async fn automation_two_factor_renders_handoff_url() {
        let dispatch = Arc::new(TestChatSessionDispatch::new());
        dispatch.set_active_session(
            "tenant-1",
            "user-1",
            Some(ActiveSession {
                session_id: "session-abc".to_string(),
                org_id: "tenant-1".to_string(),
                user_id: "user-1".to_string(),
            }),
        );
        let extras = serde_json::json!({"visual_handoff_url": "https://example.com/handoff/42"});
        let sink = ChatSessionSink::new(dispatch.clone());
        let notif = sample_notification(NotificationKind::AutomationTwoFactor, extras);
        let delivery = sample_delivery(&notif);
        sink.deliver(&notif, &delivery, &serde_json::Value::Null)
            .await
            .expect("deliver");
        let recorded = dispatch.injected();
        let body = &recorded[0].rendered_body;
        assert!(
            body.contains("[https://example.com/handoff/42](https://example.com/handoff/42)"),
            "rendered body should contain a markdown link: {body}",
        );
        assert!(body.contains("2FA"), "hint mentions 2FA: {body}");
    }

    #[tokio::test]
    async fn retract_invokes_dispatch_when_external_ref_decodable() {
        let dispatch = Arc::new(TestChatSessionDispatch::new());
        let sink = ChatSessionSink::new(dispatch.clone());
        let notif = sample_notification(NotificationKind::General, serde_json::Value::Null);
        let mut delivery = sample_delivery(&notif);
        delivery.external_ref = Some(format!(
            "{}{}:{}",
            EXTERNAL_REF_PREFIX, "session-abc", "msg-1"
        ));
        sink.retract(&delivery).await.expect("retract");
        let recorded = dispatch.retracted();
        assert_eq!(recorded.len(), 1, "retract recorded");
        assert_eq!(recorded[0].session_id, "session-abc");
        assert_eq!(recorded[0].message_id, "msg-1");
    }

    #[tokio::test]
    async fn retract_is_noop_when_external_ref_unrecognized() {
        let dispatch = Arc::new(TestChatSessionDispatch::new());
        let sink = ChatSessionSink::new(dispatch.clone());
        let notif = sample_notification(NotificationKind::General, serde_json::Value::Null);
        let mut delivery = sample_delivery(&notif);
        delivery.external_ref = Some("not-our-format".to_string());
        sink.retract(&delivery).await.expect("retract should be a no-op");
        assert!(
            dispatch.retracted().is_empty(),
            "dispatch retract should NOT have fired",
        );
    }

    #[tokio::test]
    async fn role_recipient_returns_unavailable() {
        let dispatch = Arc::new(TestChatSessionDispatch::new());
        let sink = ChatSessionSink::new(dispatch.clone());
        let mut notif = sample_notification(NotificationKind::General, serde_json::Value::Null);
        notif.recipient = NotificationRecipient::Role {
            org_id: "tenant-1".to_string(),
            role: "ops".to_string(),
        };
        let delivery = sample_delivery(&notif);
        let err = sink
            .deliver(&notif, &delivery, &serde_json::Value::Null)
            .await
            .expect_err("role recipient");
        assert!(matches!(err, SinkError::Unavailable(_)), "got {err:?}");
    }

    #[tokio::test]
    async fn external_ref_round_trip() {
        let m = MessageRef {
            session_id: "sess".to_string(),
            message_id: "msg".to_string(),
        };
        let enc = encode_external_ref(&m);
        let back = decode_external_ref(&enc).expect("decode");
        assert_eq!(back, m);
        // Malformed.
        assert!(decode_external_ref("garbage").is_none());
        assert!(decode_external_ref("chat_session:").is_none());
        assert!(decode_external_ref("chat_session::msg").is_none());
        assert!(decode_external_ref("chat_session:sess:").is_none());
    }

    #[tokio::test]
    async fn capabilities_match_spec() {
        let dispatch = Arc::new(TestChatSessionDispatch::new());
        let sink = ChatSessionSink::new(dispatch);
        let caps = sink.capabilities();
        assert!(caps.supports_rich_content);
        assert!(!caps.supports_attachments);
        assert!(caps.supports_interactive_response);
        assert!(caps.supports_retraction);
        assert!(caps.content_formats.contains(&ContentFormat::Markdown));
        assert!(caps.content_formats.contains(&ContentFormat::Text));
    }
}
