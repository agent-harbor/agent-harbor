// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The `Push` sink (Notification-Routing A.10c): delivery to the user's
//! subscribed devices through pluggable [`PushProvider`]s. Built in: Web Push
//! ([`WebPushProvider`], provider id `webpush`) for the PWA; APNs and FCM are
//! planned for the native shell (A.11).
//!
//! `specs/Notification-Routing.md` § Per-Sink Configuration Reference → Push
//! fixes the wire contract the PWA's service worker consumes:
//!
//! * the payload is JSON, at most [`MAX_PAYLOAD_BYTES`] before encryption:
//!   `{ v, kind: "call"|"notification"|"retract", id, delivery_id, tag, title,
//!   body, url, urgency, actions?, badge?, expires_at? }`, `tag` = the
//!   notification id; `kind` and `actions` (`{action, title}`) are what the
//!   PWA's service worker reads (`specs/Phone-PWA.md` § Push);
//! * `Urgency: high` and a short `TTL` for High and Critical notifications
//!   (RFC 8030 § 5.2–5.3), `normal` and the route's `ttl_secs` otherwise;
//! * `Topic` = the notification id without hyphens, so the push service
//!   replaces an undelivered notification with its retract (RFC 8030 § 5.4 allows
//!   at most 32 base64url characters);
//! * a 404 or 410 from the push service deletes the subscription.
//!
//! Which subscriptions a delivery goes to: the device the presence-aware
//! resolver chose (`sink_config.device_id`), else every subscription of the
//! recipient user.

pub mod webpush_crypto;

use crate::model::{
    ContentFormat, Delivery, DeliveryReceipt, Notification, NotificationKind,
    NotificationRecipient, SinkCapabilities, SinkKind, Urgency,
};
use crate::sink::{Sink, SinkError};
use crate::store::{NotificationStore, PushSubscription};
use async_trait::async_trait;
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::Duration;
use uuid::Uuid;
use webpush_crypto::{VapidKey, encrypt_aes128gcm};

/// The sink id the `Push` sink registers under.
pub const PUSH_SINK_ID: &str = "push";

/// The payload ceiling before encryption (spec § Push).
pub const MAX_PAYLOAD_BYTES: usize = 3072;

/// TTL for a notification that is not urgent, when the route sets none.
pub const DEFAULT_TTL_SECS: u32 = 3600;

/// TTL for a High or Critical notification when the route sets none: a ring
/// that arrives after its target's turn is over is worse than none.
pub const URGENT_TTL_SECS: u32 = 45;

/// One message for a push service, before encryption.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PushMessage {
    /// The JSON payload (spec § Push).
    pub payload: Vec<u8>,
    /// `high` or `normal` (RFC 8030 § 5.3).
    pub urgency: &'static str,
    /// Seconds the push service may hold the message (RFC 8030 § 5.2).
    pub ttl_secs: u32,
    /// Replacement key (RFC 8030 § 5.4).
    pub topic: String,
}

/// What the push service said.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PushSendOutcome {
    /// Accepted for delivery (201).
    Accepted,
    /// The subscription no longer exists (404 or 410): delete it.
    Gone,
}

/// Errors a provider reports for one send.
#[derive(Debug, thiserror::Error)]
pub enum PushError {
    /// A transport error or a 5xx/429: worth retrying.
    #[error("push service temporarily failed: {0}")]
    Transient(String),
    /// Refused for good (a 4xx other than 404/410, bad keys).
    #[error("push refused: {0}")]
    Rejected(String),
}

/// A push provider: Web Push now, APNs and FCM later.
#[async_trait]
pub trait PushProvider: Send + Sync {
    /// The value in `push_subscriptions.provider` this provider serves.
    fn provider_id(&self) -> &str;
    /// Send one message to one subscription.
    async fn send(
        &self,
        sub: &PushSubscription,
        msg: &PushMessage,
    ) -> Result<PushSendOutcome, PushError>;
}

/// The Web Push provider: RFC 8291 encryption, RFC 8292 VAPID, RFC 8030
/// delivery.
pub struct WebPushProvider {
    client: reqwest::Client,
    vapid: VapidKey,
    subject: String,
}

impl WebPushProvider {
    /// A provider signing with `vapid`, naming `subject` (the hub's origin
    /// or a `mailto:` contact, RFC 8292 § 2.1) in its JWTs.
    pub fn new(vapid: VapidKey, subject: impl Into<String>) -> Result<Self, PushError> {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(10))
            .build()
            .map_err(|e| PushError::Rejected(format!("cannot build an HTTP client: {e}")))?;
        Ok(Self {
            client,
            vapid,
            subject: subject.into(),
        })
    }

    /// The public key browsers pass as `applicationServerKey`.
    pub fn public_key(&self) -> &str {
        self.vapid.public_b64()
    }
}

#[async_trait]
impl PushProvider for WebPushProvider {
    fn provider_id(&self) -> &str {
        "webpush"
    }

    async fn send(
        &self,
        sub: &PushSubscription,
        msg: &PushMessage,
    ) -> Result<PushSendOutcome, PushError> {
        let body = encrypt_aes128gcm(&msg.payload, &sub.p256dh, &sub.auth_secret)
            .map_err(|e| PushError::Rejected(e.to_string()))?;
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or_default();
        let authorization = self
            .vapid
            .authorization(&sub.endpoint, &self.subject, now)
            .map_err(|e| PushError::Rejected(e.to_string()))?;
        let response = self
            .client
            .post(&sub.endpoint)
            .header("Content-Encoding", "aes128gcm")
            .header("Content-Type", "application/octet-stream")
            .header("TTL", msg.ttl_secs.to_string())
            .header("Urgency", msg.urgency)
            .header("Topic", &msg.topic)
            .header("Authorization", authorization)
            .body(body)
            .send()
            .await
            .map_err(|e| PushError::Transient(e.to_string()))?;
        let status = response.status();
        match status.as_u16() {
            200..=299 => Ok(PushSendOutcome::Accepted),
            404 | 410 => Ok(PushSendOutcome::Gone),
            429 | 500..=599 => Err(PushError::Transient(format!(
                "push service answered {status}"
            ))),
            _ => Err(PushError::Rejected(format!(
                "push service answered {status}"
            ))),
        }
    }
}

/// The `Push` sink.
pub struct PushSink {
    store: Arc<NotificationStore>,
    providers: Vec<Arc<dyn PushProvider>>,
}

impl PushSink {
    /// A sink sending through `providers`, looking subscriptions up in
    /// `store`.
    pub fn new(store: Arc<NotificationStore>, providers: Vec<Arc<dyn PushProvider>>) -> Self {
        Self { store, providers }
    }

    fn provider_for(&self, sub: &PushSubscription) -> Option<&Arc<dyn PushProvider>> {
        self.providers.iter().find(|p| p.provider_id() == sub.provider)
    }

    /// Send `msg` to each subscription; returns the ids that accepted.
    /// Subscriptions the push service no longer knows are deleted.
    async fn send_all(
        &self,
        org_id: &str,
        subs: &[PushSubscription],
        msg: &PushMessage,
    ) -> (Vec<Uuid>, Vec<String>) {
        let mut accepted = Vec::new();
        let mut errors = Vec::new();
        for sub in subs {
            let Some(provider) = self.provider_for(sub) else {
                errors.push(format!("{}: no provider for {}", sub.id, sub.provider));
                continue;
            };
            match provider.send(sub, msg).await {
                Ok(PushSendOutcome::Accepted) => {
                    let _ = self.store.record_push_outcome(org_id, sub.id, Ok(())).await;
                    accepted.push(sub.id);
                }
                Ok(PushSendOutcome::Gone) => {
                    tracing::info!(subscription = %sub.id, "push service no longer knows the subscription; deleting it");
                    let _ = self.store.delete_push_subscription(org_id, None, sub.id).await;
                    errors.push(format!("{}: gone", sub.id));
                }
                Err(err) => {
                    let message = err.to_string();
                    let _ = self.store.record_push_outcome(org_id, sub.id, Err(&message)).await;
                    errors.push(format!("{}: {message}", sub.id));
                }
            }
        }
        (accepted, errors)
    }
}

fn urgency_str(urgency: Urgency) -> &'static str {
    match urgency {
        Urgency::Low => "low",
        Urgency::Medium => "medium",
        Urgency::High => "high",
        Urgency::Critical => "critical",
    }
}

/// The `Topic` for a notification: its id without hyphens (32 characters of
/// the base64url alphabet, RFC 8030 § 5.4).
pub fn topic_for(notification_id: Uuid) -> String {
    notification_id.simple().to_string()
}

/// The payload's `kind`: `call` for an urgent call, which the PWA's service
/// worker keeps showing until it is acted on or retracted, else
/// `notification` (`specs/Phone-PWA.md` § Push).
fn push_kind(notif: &Notification) -> &'static str {
    if notif.kind == NotificationKind::UrgentCall {
        "call"
    } else {
        "notification"
    }
}

/// The notification's actions in the Notifications API's shape,
/// `{action, title}`
/// (<https://notifications.spec.whatwg.org/#dictdef-notificationaction>).
/// Publishers name an action `id` (the shape the screen sink passes on) or
/// `action`; an entry with neither, or without a title, is dropped.
fn push_actions(actions: &Value) -> Option<Value> {
    let mapped: Vec<Value> = actions
        .as_array()?
        .iter()
        .filter_map(|a| {
            let name = a.get("action").or_else(|| a.get("id")).and_then(Value::as_str)?;
            let title = a.get("title").and_then(Value::as_str)?;
            Some(json!({ "action": name, "title": title }))
        })
        .collect();
    (!mapped.is_empty()).then_some(Value::Array(mapped))
}

/// Build a notification's payload (`kind` `call` or `notification`),
/// trimming the body so the JSON stays within [`MAX_PAYLOAD_BYTES`].
pub fn notify_payload(notif: &Notification, delivery: &Delivery, sink_config: &Value) -> Vec<u8> {
    let id = notif.id.to_string();
    let url = sink_config
        .get("url_template")
        .and_then(Value::as_str)
        .map(|t| t.replace("{id}", &id))
        .unwrap_or_else(|| format!("/?notification={id}"));
    let mut payload = json!({
        "v": 1,
        "kind": push_kind(notif),
        "id": id,
        "delivery_id": delivery.id.to_string(),
        "tag": id,
        "title": notif.payload.title,
        "body": notif.payload.body.clone().unwrap_or_default(),
        "url": url,
        "urgency": urgency_str(notif.urgency),
    });
    if let Some(actions) = notif.payload.extras.get("actions").and_then(push_actions) {
        payload["actions"] = actions;
    }
    if let Some(expires) = notif.expires_at {
        payload["expires_at"] = json!(expires.to_rfc3339());
    }
    let mut bytes = serde_json::to_vec(&payload).expect("JSON value serializes");
    // Trim the body (then the title) on character boundaries until it fits.
    while bytes.len() > MAX_PAYLOAD_BYTES {
        let over = bytes.len() - MAX_PAYLOAD_BYTES;
        let field = if payload["body"].as_str().is_some_and(|b| !b.is_empty()) {
            "body"
        } else {
            "title"
        };
        let text = payload[field].as_str().unwrap_or_default().to_string();
        let keep = text.chars().count().saturating_sub(over.max(1) + 1);
        let mut trimmed: String = text.chars().take(keep).collect();
        trimmed.push('…');
        if trimmed.chars().count() >= text.chars().count() {
            // Nothing left to trim (pathological extras); stop rather than loop.
            break;
        }
        payload[field] = json!(trimmed);
        bytes = serde_json::to_vec(&payload).expect("JSON value serializes");
    }
    bytes
}

fn message_for(notif: &Notification, payload: Vec<u8>, sink_config: &Value) -> PushMessage {
    let urgent = matches!(notif.urgency, Urgency::High | Urgency::Critical)
        || sink_config.get("urgency").and_then(Value::as_str) == Some("high");
    let ttl_secs = sink_config
        .get("ttl_secs")
        .and_then(Value::as_u64)
        .and_then(|t| u32::try_from(t).ok())
        .unwrap_or(if urgent {
            URGENT_TTL_SECS
        } else {
            DEFAULT_TTL_SECS
        });
    PushMessage {
        payload,
        urgency: if urgent { "high" } else { "normal" },
        ttl_secs,
        topic: topic_for(notif.id),
    }
}

#[async_trait]
impl Sink for PushSink {
    fn sink_id(&self) -> &str {
        PUSH_SINK_ID
    }

    fn sink_kind(&self) -> SinkKind {
        SinkKind::Push
    }

    fn capabilities(&self) -> SinkCapabilities {
        SinkCapabilities {
            supports_rich_content: false,
            supports_attachments: false,
            supports_interactive_response: true,
            supports_retraction: true,
            max_payload_bytes: Some(MAX_PAYLOAD_BYTES),
            content_formats: vec![ContentFormat::Text],
        }
    }

    async fn deliver(
        &self,
        notif: &Notification,
        delivery: &Delivery,
        sink_config: &Value,
    ) -> Result<DeliveryReceipt, SinkError> {
        let NotificationRecipient::User(user_id) = &notif.recipient else {
            return Err(SinkError::Rejected(
                "push goes to a user recipient only".to_string(),
            ));
        };
        let mut subs = self
            .store
            .list_push_subscriptions(&notif.org_id, user_id)
            .await
            .map_err(|e| SinkError::Internal(e.to_string()))?;
        if let Some(device) = sink_config.get("device_id").and_then(Value::as_str) {
            subs.retain(|s| s.device_id == device);
        }
        if subs.is_empty() {
            return Err(SinkError::Unavailable(format!(
                "{user_id} has no push subscription"
            )));
        }
        let msg = message_for(
            notif,
            notify_payload(notif, delivery, sink_config),
            sink_config,
        );
        let (accepted, errors) = self.send_all(&notif.org_id, &subs, &msg).await;
        if accepted.is_empty() {
            return Err(SinkError::Transient(errors.join("; ")));
        }
        // The subscriptions that took the notification are the ones a retract goes to.
        let external_ref = json!({ "org_id": notif.org_id, "subscriptions": accepted }).to_string();
        Ok(DeliveryReceipt {
            external_ref: Some(external_ref),
            inline_response: None,
        })
    }

    async fn retract(&self, delivery: &Delivery) -> Result<(), SinkError> {
        let Some(reference) = delivery.external_ref.as_deref() else {
            return Ok(());
        };
        let reference: Value = serde_json::from_str(reference)
            .map_err(|e| SinkError::Internal(format!("bad push external_ref: {e}")))?;
        let org_id = reference["org_id"].as_str().unwrap_or_default().to_string();
        let ids: Vec<Uuid> = reference["subscriptions"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|v| v.as_str().and_then(|s| Uuid::parse_str(s).ok()))
            .collect();
        let mut subs = Vec::new();
        for id in ids {
            if let Some(sub) = self
                .store
                .get_push_subscription(&org_id, id)
                .await
                .map_err(|e| SinkError::Internal(e.to_string()))?
            {
                subs.push(sub);
            }
        }
        let tag = delivery.notification_id.to_string();
        let payload = serde_json::to_vec(&json!({
            "v": 1,
            "kind": "retract",
            "id": tag,
            "delivery_id": delivery.id.to_string(),
            "tag": tag,
        }))
        .expect("JSON value serializes");
        let msg = PushMessage {
            payload,
            urgency: "high",
            ttl_secs: DEFAULT_TTL_SECS,
            topic: topic_for(delivery.notification_id),
        };
        self.send_all(&org_id, &subs, &msg).await;
        // Retraction is best effort (spec § Retraction semantics).
        Ok(())
    }

    async fn is_available(&self) -> bool {
        !self.providers.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn actions_take_the_notifications_api_shape_and_malformed_ones_are_dropped() {
        let given = json!([
            { "id": "answer", "title": "Answer" },
            { "action": "decline", "title": "Decline" },
            { "id": "untitled" },
            { "title": "nameless" },
            "not an object",
        ]);
        assert_eq!(
            push_actions(&given),
            Some(json!([
                { "action": "answer", "title": "Answer" },
                { "action": "decline", "title": "Decline" },
            ]))
        );
        assert_eq!(
            push_actions(&json!([{ "id": "x" }])),
            None,
            "nothing usable: no actions field"
        );
        assert_eq!(
            push_actions(&json!({ "id": "x", "title": "X" })),
            None,
            "not a list"
        );
    }
}
