// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The [`SmsSink`] — A.7 sink that delivers a notification as an SMS
//! through a pluggable [`SmsProvider`] (Twilio is the reference impl;
//! tests use [`TestSmsProvider`]).
//!
//! ## Rendering
//!
//! SMS bodies are short.  The sink builds the body from the
//! notification's `title` + `body` (newline-separated), truncates to
//! `max_body_chars` (default 320), and — when
//! `include_response_url=true` (the default) — appends a URL pointing
//! at the WebUI notification detail page so the recipient can respond
//! out-of-band.
//!
//! The URL appendix is composed as:
//!
//! ```text
//! \n<host_base_url>/api/v1/notifications/{notification_id}
//! ```
//!
//! When the URL appendix would push the message past `max_body_chars`,
//! the **body** is truncated harder so the URL fits.  Receivers
//! depending on the URL to respond would rather see a truncated body
//! than a missing URL.
//!
//! ## Per-route `sink_config` keys
//!
//! All keys are optional:
//!
//!   * `to_number` — explicit recipient phone number.  Overrides the
//!     fallback (`notification.payload.extras.sms_to`).  Required
//!     unless the fallback is populated.
//!   * `max_body_chars` (number) — truncation cap.  Default 320.
//!   * `include_response_url` (bool) — append the URL appendix.  Default
//!     `true`.
//!   * `host_base_url` (string) — base URL to compose the WebUI
//!     notification detail link.  Default `""` (no base — the appendix
//!     uses just `/api/v1/notifications/{id}` which the recipient must
//!     resolve against their AH deployment).
//!   * `provider_id` — informational; the provider is selected at sink
//!     registration time, not per-route.  We log a warning when a
//!     route's `provider_id` doesn't match the configured provider's
//!     id (helps operators catch misconfigurations).
//!
//! ## Retraction
//!
//! `retract` is a no-op — SMS cannot be unsent.

pub mod test_provider;
pub mod twilio;

use crate::model::{
    ContentFormat, Delivery, DeliveryReceipt, Notification, NotificationRecipient,
    SinkCapabilities, SinkKind,
};
use crate::sink::{Sink, SinkError};
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use std::sync::Arc;

pub use test_provider::TestSmsProvider;
pub use twilio::TwilioProvider;

/// Canonical sink id used across the registry, the routes table, and
/// `notification_deliveries.sink_id`.
pub const SMS_SINK_ID: &str = "sms";

/// Default truncation cap for SMS bodies.
const DEFAULT_MAX_BODY_CHARS: usize = 320;

/// Errors a [`SmsProvider`] may surface.  The sink maps these into
/// [`SinkError`] variants.
#[derive(Debug, thiserror::Error)]
pub enum SmsProviderError {
    /// Provider is unreachable / credentials missing.
    #[error("sms provider unavailable: {0}")]
    Unavailable(String),
    /// Provider rejected the message (bad number, invalid characters).
    #[error("sms provider rejected: {0}")]
    Rejected(String),
    /// Transient transport-level failure — the sink may retry.
    #[error("transient sms provider error: {0}")]
    Transient(String),
    /// Internal provider-side bug; surfaced as a hard failure.
    #[error("internal sms provider error: {0}")]
    Internal(String),
}

/// Receipt from a successful `send_sms` call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SmsReceipt {
    /// Provider's message id (Twilio SID, SNS message id, etc.).
    /// Round-trips into `notification_deliveries.external_ref`.
    pub provider_message_id: String,
    pub sent_at: DateTime<Utc>,
}

/// Pluggable SMS transport.  See [`TwilioProvider`] (production) and
/// [`TestSmsProvider`] (tests).
#[async_trait]
pub trait SmsProvider: Send + Sync {
    /// Stable id used in tracing + the optional sink_config
    /// `provider_id` cross-check.
    fn id(&self) -> &str;

    /// Send `body` to `to`.
    async fn send_sms(&self, to: &str, body: &str) -> Result<SmsReceipt, SmsProviderError>;

    /// Quick health probe.  Default: always healthy — providers that
    /// can pre-check should override.
    async fn is_available(&self) -> bool {
        true
    }
}

/// Sms sink.  Holds an `Arc<dyn SmsProvider>` for the underlying
/// transport.
pub struct SmsSink {
    provider: Arc<dyn SmsProvider>,
    sink_id: String,
}

impl SmsSink {
    /// Build a sink against the supplied provider.
    pub fn new(provider: Arc<dyn SmsProvider>) -> Self {
        Self {
            provider,
            sink_id: SMS_SINK_ID.to_string(),
        }
    }

    /// Override the canonical sink id (rare — used when a deployment
    /// wires multiple SMS sinks, e.g. one Twilio + one Vonage).
    pub fn with_sink_id(mut self, id: impl Into<String>) -> Self {
        self.sink_id = id.into();
        self
    }

    /// Borrow the configured provider — useful for tests that want to
    /// drive the provider directly.
    pub fn provider(&self) -> &Arc<dyn SmsProvider> {
        &self.provider
    }
}

#[async_trait]
impl Sink for SmsSink {
    fn sink_id(&self) -> &str {
        &self.sink_id
    }

    fn sink_kind(&self) -> SinkKind {
        SinkKind::Sms
    }

    fn capabilities(&self) -> SinkCapabilities {
        SinkCapabilities {
            // SMS is plain text — no markdown, no html.
            supports_rich_content: false,
            // SMS doesn't carry attachments (MMS would, but we treat
            // that as a separate sink kind).
            supports_attachments: false,
            // The recipient responds via the URL appendix, not in-place.
            supports_interactive_response: false,
            // Cannot un-send.
            supports_retraction: false,
            // SMS has a hard limit; reuse the same default the sink
            // uses for truncation so the router can apply the same
            // budget at routing time.
            max_payload_bytes: Some(DEFAULT_MAX_BODY_CHARS),
            content_formats: vec![ContentFormat::Text],
        }
    }

    async fn deliver(
        &self,
        notif: &Notification,
        _delivery: &Delivery,
        sink_config: &serde_json::Value,
    ) -> Result<DeliveryReceipt, SinkError> {
        // Resolve the recipient phone number.  Order:
        //   1. sink_config.to_number (per-route explicit override)
        //   2. notif.payload.extras.sms_to (per-notification fallback)
        //   3. fail with Unavailable so the router can fall through.
        let to_number = sink_config
            .get("to_number")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string())
            .or_else(|| {
                notif
                    .payload
                    .extras
                    .get("sms_to")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string())
            })
            .or_else(|| match &notif.recipient {
                // Fallback: when the user id looks like an E.164
                // phone number (starts with '+' and is otherwise
                // digits), use it.  Tenants that use phone numbers as
                // user ids get free routing this way; other tenants
                // need to populate `to_number`.
                NotificationRecipient::User(id)
                    if id.starts_with('+') && id.chars().skip(1).all(|c| c.is_ascii_digit()) =>
                {
                    Some(id.clone())
                }
                _ => None,
            })
            .ok_or_else(|| {
                SinkError::Unavailable(
                    "sms sink: no recipient phone number (sink_config.to_number / \
                     extras.sms_to / E.164 recipient user id)"
                        .to_string(),
                )
            })?;

        let max_body_chars = sink_config
            .get("max_body_chars")
            .and_then(|v| v.as_u64())
            .map(|n| n as usize)
            .unwrap_or(DEFAULT_MAX_BODY_CHARS);
        let include_response_url = sink_config
            .get("include_response_url")
            .and_then(|v| v.as_bool())
            .unwrap_or(true);
        let host_base_url = sink_config
            .get("host_base_url")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim_end_matches('/')
            .to_string();

        // Optional provider_id cross-check.
        if let Some(declared) = sink_config.get("provider_id").and_then(|v| v.as_str()) {
            if declared != self.provider.id() {
                tracing::warn!(
                    route_provider_id = declared,
                    actual_provider_id = self.provider.id(),
                    "sms sink: route's provider_id does not match registered provider; \
                     sending via the registered provider anyway",
                );
            }
        }

        // Compose the body.
        let body = compose_sms_body(notif, max_body_chars, include_response_url, &host_base_url);

        let receipt =
            self.provider.send_sms(&to_number, &body).await.map_err(map_provider_error)?;

        Ok(DeliveryReceipt {
            external_ref: Some(receipt.provider_message_id),
            inline_response: None,
        })
    }

    async fn retract(&self, _delivery: &Delivery) -> Result<(), SinkError> {
        // SMS cannot be unsent.
        Ok(())
    }

    async fn is_available(&self) -> bool {
        self.provider.is_available().await
    }
}

/// Map a [`SmsProviderError`] into a [`SinkError`].
fn map_provider_error(err: SmsProviderError) -> SinkError {
    match err {
        SmsProviderError::Unavailable(m) => SinkError::Unavailable(m),
        SmsProviderError::Rejected(m) => SinkError::Rejected(m),
        SmsProviderError::Transient(m) => SinkError::Transient(m),
        SmsProviderError::Internal(m) => SinkError::Internal(m),
    }
}

/// Build the SMS body given the truncation budget + URL-appendix
/// choice.
///
/// Truncation rules:
///   * Compute the (optional) URL appendix string first.
///   * Reserve `appendix.chars().count()` characters in the budget.
///   * Truncate the body content (title + body) to fit the remainder.
///   * Append the appendix.
///
/// When `max_body_chars` is smaller than the appendix alone, the
/// appendix is also truncated — but in practice this never happens for
/// realistic configurations.
///
/// Truncation is on character boundaries (chars(), not bytes) so we
/// never split a multi-byte codepoint.  When truncating, we replace
/// the last reserved character with `…` (U+2026 HORIZONTAL ELLIPSIS,
/// 1 codepoint) so the recipient sees the truncation marker.
pub fn compose_sms_body(
    notif: &Notification,
    max_body_chars: usize,
    include_response_url: bool,
    host_base_url: &str,
) -> String {
    // 1. Build the raw content: title + (newline + body)?
    let title = notif.payload.title.trim();
    let body = notif.payload.body.as_deref().map(|s| s.trim()).unwrap_or("");
    let mut content = String::new();
    if !title.is_empty() {
        content.push_str(title);
    }
    if !body.is_empty() {
        if !content.is_empty() {
            content.push('\n');
        }
        content.push_str(body);
    }

    // 2. Build the URL appendix.
    let appendix = if include_response_url {
        if host_base_url.is_empty() {
            format!("\n/api/v1/notifications/{}", notif.id)
        } else {
            format!("\n{host_base_url}/api/v1/notifications/{}", notif.id)
        }
    } else {
        String::new()
    };
    let appendix_chars = appendix.chars().count();

    // 3. Truncate the content to fit.
    if appendix_chars >= max_body_chars {
        // Pathological: the appendix alone exceeds the budget.  Send
        // just the truncated appendix; receiver may not be able to
        // resolve it but at least the message lands.
        return appendix.chars().take(max_body_chars).collect();
    }
    let budget_for_content = max_body_chars - appendix_chars;
    let content_chars = content.chars().count();
    let truncated_content: String = if content_chars <= budget_for_content {
        content
    } else if budget_for_content == 0 {
        String::new()
    } else {
        // Reserve 1 character for the ellipsis marker.
        let take = budget_for_content - 1;
        let mut s: String = content.chars().take(take).collect();
        s.push('…');
        s
    };

    // 4. Concatenate.
    let mut out = String::with_capacity(truncated_content.len() + appendix.len());
    out.push_str(&truncated_content);
    out.push_str(&appendix);
    out
}

// ============================================================================
// Tests
// ============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{
        ContentFormat, DeliveryState, Notification, NotificationKind, NotificationPayload,
        NotificationRecipient, NotificationSource, NotificationState, Urgency,
    };
    use uuid::Uuid;

    fn sample_notification(title: &str, body: Option<&str>) -> Notification {
        Notification {
            id: Uuid::now_v7(),
            org_id: "tenant-1".to_string(),
            recipient: NotificationRecipient::User("u".to_string()),
            kind: NotificationKind::General,
            urgency: Urgency::Medium,
            source: NotificationSource::Infrastructure {
                component: "tests".to_string(),
            },
            trust: crate::model::Trust::Substrate,
            payload: NotificationPayload {
                title: title.to_string(),
                body: body.map(|s| s.to_string()),
                body_format: ContentFormat::Text,
                attachments: vec![],
                extras: serde_json::Value::Null,
            },
            expect_response: false,
            response_schema: None,
            state: NotificationState::Pending,
            created_at: chrono::Utc::now(),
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
            sink_id: SMS_SINK_ID.to_string(),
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
    async fn deliver_records_send_with_full_body_under_budget() {
        let prov = Arc::new(TestSmsProvider::new("test"));
        let sink = SmsSink::new(prov.clone());
        let notif = sample_notification("hi", Some("hello world"));
        let delivery = sample_delivery(&notif);
        let cfg = serde_json::json!({
            "to_number": "+15555550100",
            "max_body_chars": 320,
            "include_response_url": false
        });
        let receipt = sink.deliver(&notif, &delivery, &cfg).await.expect("deliver");
        assert!(receipt.external_ref.is_some());
        let calls = prov.calls();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].0, "+15555550100");
        assert!(
            calls[0].1.contains("hi") && calls[0].1.contains("hello world"),
            "body should carry title + body, got {:?}",
            calls[0].1
        );
    }

    #[tokio::test]
    async fn deliver_unavailable_without_recipient() {
        let prov = Arc::new(TestSmsProvider::new("test"));
        let sink = SmsSink::new(prov);
        let notif = sample_notification("hi", None);
        let delivery = sample_delivery(&notif);
        let err = sink
            .deliver(&notif, &delivery, &serde_json::Value::Null)
            .await
            .expect_err("unavailable");
        assert!(matches!(err, SinkError::Unavailable(_)), "got {err:?}");
    }

    #[tokio::test]
    async fn deliver_falls_back_to_e164_user_recipient() {
        let prov = Arc::new(TestSmsProvider::new("test"));
        let sink = SmsSink::new(prov.clone());
        let mut notif = sample_notification("hi", Some("body"));
        notif.recipient = NotificationRecipient::User("+15555550101".to_string());
        let delivery = sample_delivery(&notif);
        sink.deliver(&notif, &delivery, &serde_json::Value::Null)
            .await
            .expect("deliver");
        let calls = prov.calls();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].0, "+15555550101");
    }

    #[test]
    fn truncation_to_320_chars_with_url_appendix() {
        // 1000-char body — far over the budget.
        let body: String = "a".repeat(1000);
        let notif = sample_notification("t", Some(&body));
        let out = compose_sms_body(&notif, 320, true, "https://ah.example");
        let n = out.chars().count();
        assert_eq!(n, 320, "must truncate to exactly 320 chars; got {n}");
        // Must end with the URL appendix.
        let id_str = notif.id.to_string();
        assert!(
            out.ends_with(&format!(
                "\nhttps://ah.example/api/v1/notifications/{id_str}"
            )),
            "must end with the URL appendix; got {out:?}",
        );
        // Ellipsis marker should be present right before the appendix.
        assert!(
            out.contains("…\nhttps://ah.example/"),
            "ellipsis should mark truncation; got {out:?}",
        );
    }

    #[test]
    fn truncation_disabled_appendix_when_flag_false() {
        let body: String = "a".repeat(500);
        let notif = sample_notification("t", Some(&body));
        let out = compose_sms_body(&notif, 320, false, "https://ah.example");
        let n = out.chars().count();
        assert_eq!(n, 320);
        assert!(!out.contains("/api/v1/notifications/"));
    }

    #[test]
    fn no_truncation_when_under_budget() {
        let notif = sample_notification("short", Some("body"));
        let out = compose_sms_body(&notif, 320, false, "");
        assert_eq!(out, "short\nbody");
    }

    #[test]
    fn capabilities_match_spec() {
        let prov = Arc::new(TestSmsProvider::new("test"));
        let sink = SmsSink::new(prov);
        let caps = sink.capabilities();
        assert!(!caps.supports_rich_content);
        assert!(!caps.supports_attachments);
        assert!(!caps.supports_interactive_response);
        assert!(!caps.supports_retraction);
        assert_eq!(caps.content_formats, vec![ContentFormat::Text]);
    }
}
