// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The [`EmailSink`] — A.5 sink that delivers a notification as an
//! outbound email through the in-tree Email-Channel adapter.
//!
//! ## How it works (high level)
//!
//! 1. Resolve the recipient → email address (currently derived from
//!    a [`NotificationRecipient::User`] with the user id treated as
//!    the email address; tenants that map user ids to mailboxes can
//!    override the dispatch trait to do the mapping).  Role and
//!    Service recipients are not applicable and return
//!    [`SinkError::Unavailable`] so the router falls through.
//! 2. If the notification carries a `correlation_id`, ask the
//!    [`EmailSendDispatch`] for the prior Message-ID; the sink fills
//!    that into the `In-Reply-To` + `References` headers.
//! 3. Render the notification per its [`NotificationKind`] +
//!    [`ContentFormat`] into a plain-text body (always) plus an
//!    optional html alternative when the body_format is
//!    [`ContentFormat::Html`] or [`ContentFormat::Markdown`].
//! 4. Submit to the dispatch.  Return a receipt whose `external_ref`
//!    is the assigned Message-ID so `retract` can be wired later if
//!    the underlying transport ever grows recall semantics.
//!
//! ## Per-route `sink_config` (plumbed in A.6)
//!
//! A.6 threaded the matched route's `sink_config` through the
//! `Sink::deliver` signature.  The email sink reads the following
//! keys from the JSON object when present (all optional):
//!
//!   * `email_install_id` — overrides the dispatch's default install
//!     selection.  Surfaced via the [`OutboundEmailMessage::from`]
//!     field when the route's `from_address` is also set; the production
//!     dispatch can also use the id to pick the right SMTP transport.
//!   * `recipient_address` — overrides the recipient resolved from the
//!     notification's `NotificationRecipient::User` id.  Use when a
//!     team-distribution-list rule should send to `team@…` regardless
//!     of which user triggered the notification.
//!   * `subject_prefix` — per-route subject prefix override.  Replaces
//!     the sink-instance-level prefix configured at registry time when
//!     present.
//!   * `from_address` — per-route override for the `From:` header.
//!
//! Operators who don't need per-route overrides leave `sink_config`
//! as `{}` and the sink uses its sink-instance defaults.
//!
//! ## Threading
//!
//! Notifications with the same `correlation_id` deliver as email
//! messages whose `In-Reply-To` + `References` headers chain back to
//! the first message's Message-ID.  The dispatch is responsible for
//! the lookup; the test double records the chain so tests can assert
//! header-correctness without inspecting raw MIME.
//!
//! ## Retraction
//!
//! `retract` is a no-op — you cannot unsend an email.  The sink
//! advertises `supports_retraction = false` in its capabilities.

use super::email_dispatch::{EmailDispatchError, EmailSendDispatch, OutboundEmailMessage};
use crate::model::{
    ContentFormat, Delivery, DeliveryReceipt, Notification, NotificationKind,
    NotificationRecipient, SinkCapabilities, SinkKind,
};
use crate::sink::{Sink, SinkError};
use async_trait::async_trait;
use std::sync::Arc;

/// Canonical sink id used across the registry, the routes table, and
/// `notification_deliveries.sink_id`.  Single instance per server in
/// the default wiring; deployments that run multiple email installs
/// per server register one [`EmailSink`] per install with a distinct
/// `sink_id` override.
pub const EMAIL_SINK_ID: &str = "email";

/// Sink that sends notifications as outbound email through the
/// in-tree Email-Channel adapter (or the [`TestEmailDispatch`] double
/// in tests).
///
/// [`TestEmailDispatch`]: super::email_test_dispatch::TestEmailDispatch
pub struct EmailSink {
    dispatch: Arc<dyn EmailSendDispatch>,
    /// Optional subject prefix prepended to every notification's title
    /// (e.g. `"[AH]"`).  Per-route override planned for the
    /// route-aware delivery refactor (see module docs).
    subject_prefix: Option<String>,
    /// Stable sink id.  Defaults to [`EMAIL_SINK_ID`]; deployments
    /// wiring multiple email sinks override per-instance.
    sink_id: String,
    /// Default From address — when set, used as the `from` field on
    /// every outbound message; otherwise the dispatch picks the
    /// install's default bot mailbox.
    default_from: Option<String>,
}

impl EmailSink {
    /// Build a sink against the supplied dispatch.  Production wiring
    /// passes a real `EmailSendDispatch` impl that talks to the
    /// Email-Channel adapter; tests pass a
    /// [`TestEmailDispatch`](super::email_test_dispatch::TestEmailDispatch).
    pub fn new(dispatch: Arc<dyn EmailSendDispatch>) -> Self {
        Self {
            dispatch,
            subject_prefix: None,
            sink_id: EMAIL_SINK_ID.to_string(),
            default_from: None,
        }
    }

    /// Set a subject-prefix prepended to every notification's title.
    pub fn with_subject_prefix(mut self, prefix: impl Into<String>) -> Self {
        self.subject_prefix = Some(prefix.into());
        self
    }

    /// Override the sink_id from the default [`EMAIL_SINK_ID`].
    pub fn with_sink_id(mut self, id: impl Into<String>) -> Self {
        self.sink_id = id.into();
        self
    }

    /// Set a default `From:` address used on every outbound message.
    pub fn with_default_from(mut self, from: impl Into<String>) -> Self {
        self.default_from = Some(from.into());
        self
    }
}

#[async_trait]
impl Sink for EmailSink {
    fn sink_id(&self) -> &str {
        &self.sink_id
    }

    fn sink_kind(&self) -> SinkKind {
        SinkKind::Email
    }

    fn capabilities(&self) -> SinkCapabilities {
        SinkCapabilities {
            // Email naturally carries html-multipart alternatives.
            supports_rich_content: true,
            // The Email-Channel adapter's outbound builder supports
            // attachments via MIME parts; A.5 keeps the body
            // single-part for simplicity but advertises the capability
            // so the router doesn't downgrade.
            supports_attachments: true,
            // The user responds by sending a follow-up email, which the
            // Email-Channel inbound dispatcher handles separately; the
            // sink itself does not collect responses in-place.
            supports_interactive_response: false,
            // Email cannot be retracted after send.
            supports_retraction: false,
            max_payload_bytes: None,
            content_formats: vec![
                ContentFormat::Text,
                ContentFormat::Markdown,
                ContentFormat::Html,
            ],
        }
    }

    async fn deliver(
        &self,
        notif: &Notification,
        delivery: &Delivery,
        sink_config: &serde_json::Value,
    ) -> Result<DeliveryReceipt, SinkError> {
        // 0. Pull per-route overrides from sink_config (A.6 plumbing).
        //    Each key is optional; missing keys fall through to the
        //    sink-instance defaults.
        let recipient_override = sink_config
            .get("recipient_address")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string());
        let subject_prefix_override = sink_config
            .get("subject_prefix")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string());
        let from_override =
            sink_config.get("from_address").and_then(|v| v.as_str()).map(|s| s.to_string());

        // 1. Resolve the recipient to an email address.  A per-route
        //    `recipient_address` (e.g. team@…) takes precedence; else
        //    we treat the user id as the address (the tenant maps user
        //    ids to mailboxes in its own user model — the sink isn't
        //    in the business of mapping); Role / Service recipients
        //    return Unavailable so the router falls through unless an
        //    explicit `recipient_address` overrides.
        let to_address = if let Some(addr) = recipient_override {
            addr
        } else {
            match &notif.recipient {
                NotificationRecipient::User(id) => id.clone(),
                NotificationRecipient::Role { .. }
                | NotificationRecipient::Service { .. }
                | NotificationRecipient::Session { .. } => {
                    return Err(SinkError::Unavailable(
                        "email sink only applies to user-style recipients; \
                         role / service recipients route via other sinks"
                            .to_string(),
                    ));
                }
            }
        };

        // 2. Look up the prior Message-ID for this correlation thread.
        //    Errors from the lookup are non-fatal — we still send the
        //    message, just without threading headers — but we surface
        //    them in tracing so misconfiguration is visible.
        let (in_reply_to, references) = match notif.correlation_id.as_deref() {
            Some(corr) => match self.dispatch.lookup_thread_root(&notif.org_id, corr).await {
                Ok(Some(prior)) => (Some(prior.clone()), vec![prior]),
                Ok(None) => (None, Vec::new()),
                Err(err) => {
                    tracing::warn!(
                        org_id = %notif.org_id,
                        correlation_id = corr,
                        error = %err,
                        "email sink: lookup_thread_root failed; sending as thread-root",
                    );
                    (None, Vec::new())
                }
            },
            None => (None, Vec::new()),
        };

        // 3. Render the body.  The `body_format` drives whether we
        //    fill the html alternative.
        let prefix = subject_prefix_override.as_deref().or(self.subject_prefix.as_deref());
        let (subject, text_body, html_body) = render_email(notif, prefix);

        // 4. Submit.
        let from = from_override.or_else(|| self.default_from.clone());
        let message = OutboundEmailMessage {
            from,
            to: to_address,
            subject,
            text_body,
            html_body,
            in_reply_to,
            references,
            notification_id: notif.id.to_string(),
            delivery_id: delivery.id.to_string(),
            org_id: notif.org_id.clone(),
            correlation_id: notif.correlation_id.clone(),
        };

        let receipt = self.dispatch.send_email(message).await.map_err(map_dispatch_error)?;

        // 5. Round-trip the assigned Message-ID through the receipt's
        //    external_ref so subsequent retries / audit logs can
        //    correlate the delivery row to the email.
        Ok(DeliveryReceipt {
            external_ref: Some(receipt.message_id),
            ..DeliveryReceipt::default()
        })
    }

    async fn retract(&self, _delivery: &Delivery) -> Result<(), SinkError> {
        // Email cannot be retracted after send.  The parent
        // notification's superseded state drives the UI fade in the
        // WebUI inbox; the recipient sees the prior email in their
        // mailbox unchanged.
        Ok(())
    }

    async fn is_available(&self) -> bool {
        self.dispatch.is_available().await
    }
}

/// Map an [`EmailDispatchError`] into a [`SinkError`].
fn map_dispatch_error(err: EmailDispatchError) -> SinkError {
    match err {
        EmailDispatchError::Unavailable(m) => SinkError::Unavailable(m),
        EmailDispatchError::Rejected(m) => SinkError::Rejected(m),
        EmailDispatchError::Internal(m) => SinkError::Internal(m),
    }
}

/// Render a notification into `(subject, text_body, html_body)`.  The
/// `body_format` drives whether the html alternative is filled.
fn render_email(
    notif: &Notification,
    subject_prefix: Option<&str>,
) -> (String, String, Option<String>) {
    let title = notif.payload.title.trim();
    let body = notif.payload.body.as_deref().unwrap_or("").trim();

    let subject = match subject_prefix {
        Some(p) if !p.is_empty() => format!("{p} {title}"),
        _ => title.to_string(),
    };

    let (text_body, html_body) = match notif.kind {
        NotificationKind::DraftApproval => render_draft_approval(notif, title, body),
        NotificationKind::AutomationTwoFactor
        | NotificationKind::AutomationCaptcha
        | NotificationKind::AutomationLoginExpired => render_automation_handoff(notif, title, body),
        _ => render_default(notif, title, body),
    };

    (subject, text_body, html_body)
}

/// Default per-kind rendering.  text_body always populated; html_body
/// filled when the source body_format is html or markdown.
fn render_default(notif: &Notification, title: &str, body: &str) -> (String, Option<String>) {
    let mut text = String::new();
    if !title.is_empty() {
        text.push_str(title);
        text.push_str("\n\n");
    }
    if !body.is_empty() {
        text.push_str(body);
        text.push('\n');
    }
    let html = match notif.payload.body_format {
        ContentFormat::Html => Some(format!(
            "<html><body><h1>{}</h1><div>{}</div></body></html>",
            html_escape(title),
            // For HTML body_format we trust the source — it's already
            // sanitized by the publisher (the spec calls for the
            // source to render trusted html into payload.body when
            // body_format=Html).
            body
        )),
        ContentFormat::Markdown if !body.is_empty() => Some(format!(
            "<html><body><h1>{}</h1><pre>{}</pre></body></html>",
            html_escape(title),
            html_escape(body),
        )),
        _ => None,
    };
    (text, html)
}

/// Draft-approval rendering: text-body carries the draft + an explicit
/// approve/reject footer; html alternative renders the same with a
/// `<blockquote>` for the draft body and an `<hr>` before the action
/// footer.
fn render_draft_approval(
    notif: &Notification,
    title: &str,
    body: &str,
) -> (String, Option<String>) {
    let extras = &notif.payload.extras;
    let draft_body = extras
        .get("draft")
        .and_then(|d| d.get("body"))
        .and_then(|b| b.as_str())
        .unwrap_or("");
    let target = extras
        .get("draft")
        .and_then(|d| d.get("target_reference"))
        .map(|v| serde_json::to_string(v).unwrap_or_else(|_| v.to_string()))
        .unwrap_or_default();

    let mut text = String::new();
    if !title.is_empty() {
        text.push_str(title);
        text.push_str("\n\n");
    }
    if !body.is_empty() {
        text.push_str(body);
        text.push_str("\n\n");
    }
    if !draft_body.is_empty() {
        text.push_str("--- Draft ---\n");
        text.push_str(draft_body);
        text.push_str("\n--- /Draft ---\n\n");
    }
    if !target.is_empty() {
        text.push_str("Target: ");
        text.push_str(&target);
        text.push_str("\n\n");
    }
    text.push_str("---\n");
    text.push_str(
        "To respond: reply with `approve`, `reject`, or `edit <text>` to drive the \
         approval state machine.  You can also use the WebUI inbox.\n",
    );

    let html = Some(format!(
        "<html><body>\
         <h1>{}</h1>\
         <p>{}</p>\
         <blockquote><pre>{}</pre></blockquote>\
         <p><b>Target:</b> <code>{}</code></p>\
         <hr/>\
         <p>To respond: reply with <code>approve</code>, <code>reject</code>, or \
         <code>edit &lt;text&gt;</code>.</p>\
         </body></html>",
        html_escape(title),
        html_escape(body),
        html_escape(draft_body),
        html_escape(&target),
    ));

    (text, html)
}

/// Automation-handoff rendering: prominent visual_handoff_url in both
/// text and html bodies.
fn render_automation_handoff(
    notif: &Notification,
    title: &str,
    body: &str,
) -> (String, Option<String>) {
    // A person-answered request arrives with its link redacted
    // (`crate::person_answer::notification_for_sink`): mail leaves the
    // machine, so it points to the inbox instead.
    let url = crate::person_answer::deliverable_handoff_url(notif).unwrap_or_default();
    let inbox_only = url.is_empty() && crate::person_answer::requires_person_answer(notif);

    let mut text = String::new();
    if !title.is_empty() {
        text.push_str(title);
        text.push_str("\n\n");
    }
    if !body.is_empty() {
        text.push_str(body);
        text.push_str("\n\n");
    }
    if !url.is_empty() {
        text.push_str("Open the visual handoff to continue: ");
        text.push_str(url);
        text.push_str("\n\n");
    } else if inbox_only {
        text.push_str(crate::person_answer::INBOX_ONLY_HINT);
        text.push_str("\n\n");
    }
    let hint = match notif.kind {
        NotificationKind::AutomationTwoFactor => "Paste the 2FA code into the visual handoff.",
        NotificationKind::AutomationCaptcha => "Solve the CAPTCHA in the visual handoff.",
        NotificationKind::AutomationLoginExpired => {
            "Re-authenticate in the visual handoff to resume."
        }
        _ => "",
    };
    if !hint.is_empty() {
        text.push_str(hint);
        text.push('\n');
    }

    let html = if url.is_empty() {
        None
    } else {
        Some(format!(
            "<html><body>\
             <h1>{}</h1>\
             <p>{}</p>\
             <p><a href=\"{}\">Open the visual handoff</a></p>\
             <p><i>{}</i></p>\
             </body></html>",
            html_escape(title),
            html_escape(body),
            html_escape(url),
            html_escape(hint),
        ))
    };

    (text, html)
}

/// Minimal HTML escaping.  We don't pull a full library because the
/// rendering surface here is fixed (we only emit our own templates)
/// and the input fields (title / body / url) are author-supplied
/// strings that should be safe to display once entity-encoded.
fn html_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(c),
        }
    }
    out
}

// ============================================================================
// Tests — narrow unit tests live here; the deep integration test lives in
// `crates/ah-rest-server/tests/notification_email_sink.rs`.
// ============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{
        ContentFormat, DeliveryState, NotificationKind, NotificationPayload, NotificationRecipient,
        NotificationSource, NotificationState, Urgency,
    };
    use crate::sinks::email_test_dispatch::TestEmailDispatch;
    use chrono::Utc;
    use uuid::Uuid;

    fn sample_notification(
        kind: NotificationKind,
        extras: serde_json::Value,
        correlation_id: Option<String>,
    ) -> Notification {
        Notification {
            id: Uuid::now_v7(),
            org_id: "tenant-1".to_string(),
            recipient: NotificationRecipient::User("alice@example.com".to_string()),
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
            correlation_id,
            idempotency_key: None,
        }
    }

    fn sample_delivery(notif: &Notification) -> Delivery {
        Delivery {
            id: Uuid::now_v7(),
            notification_id: notif.id,
            sink_id: EMAIL_SINK_ID.to_string(),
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
    async fn deliver_records_send_with_title_and_body() {
        let dispatch = Arc::new(TestEmailDispatch::new());
        let sink = EmailSink::new(dispatch.clone());
        let notif = sample_notification(NotificationKind::General, serde_json::Value::Null, None);
        let delivery = sample_delivery(&notif);
        let receipt = sink
            .deliver(&notif, &delivery, &serde_json::Value::Null)
            .await
            .expect("deliver");
        let sent = dispatch.sent();
        assert_eq!(sent.len(), 1, "exactly one send recorded");
        assert_eq!(sent[0].to, "alice@example.com");
        assert_eq!(sent[0].subject, "Hello");
        assert!(
            sent[0].text_body.contains("Hello") && sent[0].text_body.contains("world"),
            "text body should carry title + body; got {:?}",
            sent[0].text_body,
        );
        assert!(
            receipt
                .external_ref
                .as_deref()
                .map(|s| s.starts_with("test-email-msg-"))
                .unwrap_or(false),
            "receipt should carry the assigned Message-ID; got {:?}",
            receipt.external_ref,
        );
    }

    #[tokio::test]
    async fn subject_prefix_is_applied_when_configured() {
        let dispatch = Arc::new(TestEmailDispatch::new());
        let sink = EmailSink::new(dispatch.clone()).with_subject_prefix("[AH]");
        let notif = sample_notification(NotificationKind::General, serde_json::Value::Null, None);
        let delivery = sample_delivery(&notif);
        sink.deliver(&notif, &delivery, &serde_json::Value::Null)
            .await
            .expect("deliver");
        let sent = dispatch.sent();
        assert_eq!(sent[0].subject, "[AH] Hello");
    }

    #[tokio::test]
    async fn correlation_id_threads_through_in_reply_to() {
        let dispatch = Arc::new(TestEmailDispatch::new());
        let sink = EmailSink::new(dispatch.clone());

        // First notification: thread root.
        let notif1 = sample_notification(
            NotificationKind::General,
            serde_json::Value::Null,
            Some("corr-1".to_string()),
        );
        let d1 = sample_delivery(&notif1);
        sink.deliver(&notif1, &d1, &serde_json::Value::Null).await.expect("deliver 1");

        // Second notification with same correlation_id: must
        // reference the first message's Message-ID.
        let notif2 = sample_notification(
            NotificationKind::General,
            serde_json::Value::Null,
            Some("corr-1".to_string()),
        );
        let d2 = sample_delivery(&notif2);
        sink.deliver(&notif2, &d2, &serde_json::Value::Null).await.expect("deliver 2");

        let sent = dispatch.sent();
        assert_eq!(sent.len(), 2);
        assert!(
            sent[0].in_reply_to.is_none(),
            "thread-root must not have in_reply_to; got {:?}",
            sent[0].in_reply_to
        );
        let prior = sent[0].notification_id.clone();
        let _ = prior;
        assert!(
            sent[1].in_reply_to.is_some(),
            "follow-up must have in_reply_to set",
        );
        assert_eq!(
            sent[1].references.len(),
            1,
            "follow-up's References chain should carry the prior id",
        );
    }

    #[tokio::test]
    async fn role_recipient_returns_unavailable() {
        let dispatch = Arc::new(TestEmailDispatch::new());
        let sink = EmailSink::new(dispatch.clone());
        let mut notif =
            sample_notification(NotificationKind::General, serde_json::Value::Null, None);
        notif.recipient = NotificationRecipient::Role {
            org_id: "tenant-1".to_string(),
            role: "ops".to_string(),
        };
        let delivery = sample_delivery(&notif);
        let err = sink
            .deliver(&notif, &delivery, &serde_json::Value::Null)
            .await
            .expect_err("role");
        assert!(matches!(err, SinkError::Unavailable(_)), "got {err:?}");
        assert!(
            dispatch.sent().is_empty(),
            "no send should have fired for a role recipient",
        );
    }

    #[tokio::test]
    async fn draft_approval_renders_with_action_footer() {
        let dispatch = Arc::new(TestEmailDispatch::new());
        let sink = EmailSink::new(dispatch.clone());
        let extras = serde_json::json!({
            "draft": {
                "body": "Hello world draft",
                "target_reference": {"platform": "x", "user": "@alice"}
            }
        });
        let notif = sample_notification(NotificationKind::DraftApproval, extras, None);
        let delivery = sample_delivery(&notif);
        sink.deliver(&notif, &delivery, &serde_json::Value::Null)
            .await
            .expect("deliver");
        let sent = dispatch.sent();
        assert_eq!(sent.len(), 1);
        let body = &sent[0].text_body;
        assert!(body.contains("Hello world draft"), "draft body: {body}");
        assert!(body.contains("--- Draft ---"), "draft delim: {body}");
        assert!(
            body.contains("approve") && body.contains("reject") && body.contains("edit"),
            "action footer: {body}",
        );
        assert!(
            sent[0].html_body.is_some(),
            "html alternative should be present"
        );
    }

    #[tokio::test]
    async fn automation_two_factor_includes_handoff_url() {
        let dispatch = Arc::new(TestEmailDispatch::new());
        let sink = EmailSink::new(dispatch.clone());
        let extras = serde_json::json!({"visual_handoff_url": "https://example.com/handoff/42"});
        let notif = sample_notification(NotificationKind::AutomationTwoFactor, extras, None);
        let delivery = sample_delivery(&notif);
        sink.deliver(&notif, &delivery, &serde_json::Value::Null)
            .await
            .expect("deliver");
        let sent = dispatch.sent();
        let body = &sent[0].text_body;
        assert!(
            body.contains("https://example.com/handoff/42"),
            "handoff url: {body}",
        );
        assert!(body.contains("2FA"), "2FA hint: {body}");
        let html = sent[0].html_body.as_deref().expect("html alternative present for handoff");
        assert!(
            html.contains("href=\"https://example.com/handoff/42\""),
            "html should carry the link href: {html}",
        );
    }

    #[tokio::test]
    async fn capabilities_match_spec() {
        let dispatch = Arc::new(TestEmailDispatch::new());
        let sink = EmailSink::new(dispatch);
        let caps = sink.capabilities();
        assert!(caps.supports_rich_content);
        assert!(caps.supports_attachments);
        assert!(!caps.supports_interactive_response);
        assert!(!caps.supports_retraction);
        assert!(caps.content_formats.contains(&ContentFormat::Markdown));
        assert!(caps.content_formats.contains(&ContentFormat::Html));
        assert!(caps.content_formats.contains(&ContentFormat::Text));
    }

    #[tokio::test]
    async fn retract_is_noop() {
        let dispatch = Arc::new(TestEmailDispatch::new());
        let sink = EmailSink::new(dispatch);
        let notif = sample_notification(NotificationKind::General, serde_json::Value::Null, None);
        let mut delivery = sample_delivery(&notif);
        delivery.external_ref = Some("test-email-msg-1@ah.test".to_string());
        sink.retract(&delivery).await.expect("retract should be ok");
    }

    #[tokio::test]
    async fn html_body_format_emits_html_alternative() {
        let dispatch = Arc::new(TestEmailDispatch::new());
        let sink = EmailSink::new(dispatch.clone());
        let mut notif =
            sample_notification(NotificationKind::General, serde_json::Value::Null, None);
        notif.payload.body_format = ContentFormat::Html;
        notif.payload.body = Some("<p>hello</p>".to_string());
        let delivery = sample_delivery(&notif);
        sink.deliver(&notif, &delivery, &serde_json::Value::Null)
            .await
            .expect("deliver");
        let sent = dispatch.sent();
        assert!(
            sent[0].html_body.is_some(),
            "html alt should be present for Html body_format",
        );
    }

    #[tokio::test]
    async fn send_error_propagates_as_sink_error() {
        let dispatch = Arc::new(TestEmailDispatch::new());
        dispatch.force_send_error(EmailDispatchError::Rejected("invalid address".to_string()));
        let sink = EmailSink::new(dispatch);
        let notif = sample_notification(NotificationKind::General, serde_json::Value::Null, None);
        let delivery = sample_delivery(&notif);
        let err = sink
            .deliver(&notif, &delivery, &serde_json::Value::Null)
            .await
            .expect_err("rejected");
        assert!(matches!(err, SinkError::Rejected(_)), "got {err:?}");
    }
}
