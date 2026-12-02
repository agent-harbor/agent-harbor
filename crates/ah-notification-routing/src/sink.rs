// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The pluggable [`Sink`] trait + the [`SinkRegistry`] that the
//! [`NotificationRouter`](crate::router::NotificationRouter) consults at
//! publish time.
//!
//! Mirrors the spec's "Sink Trait" section (see
//! `specs/Notification-Routing.md`).  This is the A.2 deliverable
//! that establishes the trait shape; the only sink that ships at A.2 is
//! [`WebUiInboxSink`](crate::sinks::WebUiInboxSink).  Subsequent
//! milestones add `ChatSessionSink`, `EmailSink`, `WebhookSink`, etc.
//!
//! ## Async + send + sync
//!
//! Implementations must be `Send + Sync` so the router can hold them in
//! an `Arc<dyn Sink>` shared across tasks.  Methods are declared via
//! `#[async_trait]` so the trait remains object-safe (the alternative —
//! native async-fn-in-trait — is now stable, but `Arc<dyn Sink>` plus
//! generic dispatch through the registry pushes us toward `async-trait`
//! for now; we can switch when the dyn-compatibility story for native
//! AFIT settles).

use crate::model::{Delivery, DeliveryReceipt, Notification, SinkCapabilities, SinkKind};
use async_trait::async_trait;
use std::collections::HashMap;
use std::sync::{Arc, RwLock};

/// Errors a [`Sink`] may surface from `deliver` / `retract` /
/// `is_available`.  The router maps these into `Delivery.last_error`
/// strings and the parent notification's final state.
#[derive(Debug, thiserror::Error)]
pub enum SinkError {
    /// The sink is configured but currently unavailable (e.g. network
    /// outage, OAuth token expired).  Distinct from `Failed` so the
    /// router can fall through to the next sink in a FirstAvailable
    /// route without recording a permanent failure.
    #[error("sink temporarily unavailable: {0}")]
    Unavailable(String),
    /// The sink rejected the notification permanently — e.g. invalid
    /// configuration, payload too large, unsupported content format.
    /// The router will not retry; it records `Failed` and moves on.
    #[error("sink rejected delivery: {0}")]
    Rejected(String),
    /// A transient transport-level error — the router may retry per its
    /// backoff policy (A.7 webhook + SMS retry policy).  For A.2 the
    /// distinction is recorded but no retry is attempted.
    #[error("transient sink error: {0}")]
    Transient(String),
    /// Internal sink-side bug; surfaced as a hard failure.
    #[error("internal sink error: {0}")]
    Internal(String),
}

/// A pluggable destination for notifications.  See the module docs.
#[async_trait]
pub trait Sink: Send + Sync {
    /// Stable identifier for this sink instance.  Doubles as the value
    /// stored in `notification_deliveries.sink_id`, so it must be unique
    /// across the registry.  Built-in sinks use the human-readable kind
    /// name (e.g. `"webui_inbox"`); CommunicationChannel adapters use
    /// the channel id; Custom sinks use the third-party-supplied name.
    fn sink_id(&self) -> &str;

    /// The sink's discriminator kind.  The router uses this together
    /// with the route's `sink_kind` to select matching sinks.
    fn sink_kind(&self) -> SinkKind;

    /// What this sink can do.  See [`SinkCapabilities`].  Used by the
    /// router to skip sinks that can't render the notification's
    /// content format or carry its payload size.
    fn capabilities(&self) -> SinkCapabilities;

    /// Deliver the notification.  The sink may inspect `delivery.id`
    /// (UUIDv7) for idempotency keys; the receipt's `external_ref` is
    /// persisted by the router so subsequent [`Self::retract`] calls
    /// can locate the prior message.
    ///
    /// `sink_config` is the matched route's per-route configuration
    /// blob (`NotificationRoute::sink_config`).  When the router falls
    /// back to a sink without a matching route (e.g. the last-resort
    /// `webui_inbox` shortcut), `sink_config` is [`serde_json::Value::Null`].
    /// Sinks that ignore route-level config (`webui_inbox`, `chat_session`)
    /// can disregard the parameter; sinks that consume it (`email` for
    /// `email_install_id`, future `webhook` for the URL + secret) parse
    /// it inside `deliver`.  Plumbed through in A.6 per the
    /// "per-route sink_config" honesty note from A.4/A.5.
    async fn deliver(
        &self,
        notif: &Notification,
        delivery: &Delivery,
        sink_config: &serde_json::Value,
    ) -> Result<DeliveryReceipt, SinkError>;

    /// Retract a previously-delivered notification when a sibling sink
    /// has already received a response (best-effort; sinks that cannot
    /// retract return `Ok(())` and rely on TTL).  A.2's sinks all
    /// return `Ok(())`; full retraction lands in A.6 alongside the
    /// `Responded` state machine.
    async fn retract(&self, delivery: &Delivery) -> Result<(), SinkError>;

    /// Quick health probe.  Routers may consult this when picking
    /// between FirstAvailable candidates.  For DB-backed sinks (like
    /// the WebUI inbox) this returns `true` as long as the underlying
    /// store is reachable.
    async fn is_available(&self) -> bool;
}

/// A thread-safe registry of [`Sink`] instances keyed by `sink_id`.
///
/// Cheap to clone (an `Arc` around the inner state); the rest-server
/// builds one at boot and shares it with the router.
#[derive(Clone, Default)]
pub struct SinkRegistry {
    inner: Arc<RwLock<SinkRegistryInner>>,
}

#[derive(Default)]
struct SinkRegistryInner {
    by_id: HashMap<String, Arc<dyn Sink>>,
    /// The escalation engine (Notification-Routing A.10b): the
    /// presence-aware walk and failover execution. Held here because the
    /// registry is the one object every router instance shares, so every
    /// publish path walks the reach order without each constructor
    /// threading it. Weak, because the engine itself holds this registry;
    /// whoever spawned the engine's sweep owns it.
    escalator: Option<std::sync::Weak<crate::escalation::Escalator>>,
}

impl SinkRegistry {
    /// Build an empty registry.
    pub fn new() -> Self {
        Self::default()
    }

    /// Register a sink.  If a sink with the same `sink_id` is already
    /// present, the new sink replaces it.  Returns the previous sink
    /// (when any) so the caller can decide whether to log a warning.
    pub fn register(&self, sink: Arc<dyn Sink>) -> Option<Arc<dyn Sink>> {
        let id = sink.sink_id().to_string();
        let mut g = self.inner.write().expect("SinkRegistry RwLock poisoned");
        g.by_id.insert(id, sink)
    }

    /// Look up a sink by id.
    pub fn get(&self, sink_id: &str) -> Option<Arc<dyn Sink>> {
        let g = self.inner.read().expect("SinkRegistry RwLock poisoned");
        g.by_id.get(sink_id).cloned()
    }

    /// Return every registered sink whose `sink_kind()` matches the
    /// supplied kind.  Order is arbitrary (registry is hash-keyed) — the
    /// router applies its own ordering via route `priority`.
    pub fn list_kind(&self, kind: &SinkKind) -> Vec<Arc<dyn Sink>> {
        let g = self.inner.read().expect("SinkRegistry RwLock poisoned");
        g.by_id.values().filter(|s| &s.sink_kind() == kind).cloned().collect()
    }

    /// Install the escalation engine every router consults (A.10b).
    pub fn set_escalator(&self, escalator: &Arc<crate::escalation::Escalator>) {
        let mut g = self.inner.write().expect("SinkRegistry RwLock poisoned");
        g.escalator = Some(Arc::downgrade(escalator));
    }

    /// The escalation engine, while its owner keeps it alive.
    pub fn escalator(&self) -> Option<Arc<crate::escalation::Escalator>> {
        let g = self.inner.read().expect("SinkRegistry RwLock poisoned");
        g.escalator.as_ref().and_then(std::sync::Weak::upgrade)
    }

    /// Number of registered sinks; primarily for tests + diagnostics.
    pub fn len(&self) -> usize {
        let g = self.inner.read().expect("SinkRegistry RwLock poisoned");
        g.by_id.len()
    }

    /// `true` when no sinks are registered.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

// ============================================================================
// Tests
// ============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{ContentFormat, DeliveryState, Notification, NotificationId};
    use uuid::Uuid;

    /// Minimal test sink that records every deliver / retract call.
    struct CountingSink {
        id: String,
        kind: SinkKind,
        deliver_calls: std::sync::atomic::AtomicUsize,
        retract_calls: std::sync::atomic::AtomicUsize,
    }

    impl CountingSink {
        fn new(id: &str, kind: SinkKind) -> Self {
            Self {
                id: id.to_string(),
                kind,
                deliver_calls: std::sync::atomic::AtomicUsize::new(0),
                retract_calls: std::sync::atomic::AtomicUsize::new(0),
            }
        }
    }

    #[async_trait]
    impl Sink for CountingSink {
        fn sink_id(&self) -> &str {
            &self.id
        }
        fn sink_kind(&self) -> SinkKind {
            self.kind.clone()
        }
        fn capabilities(&self) -> SinkCapabilities {
            SinkCapabilities {
                supports_rich_content: true,
                supports_attachments: false,
                supports_interactive_response: false,
                supports_retraction: false,
                max_payload_bytes: None,
                content_formats: vec![ContentFormat::Text],
            }
        }
        async fn deliver(
            &self,
            _notif: &Notification,
            _delivery: &Delivery,
            _sink_config: &serde_json::Value,
        ) -> Result<DeliveryReceipt, SinkError> {
            self.deliver_calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(DeliveryReceipt::default())
        }
        async fn retract(&self, _delivery: &Delivery) -> Result<(), SinkError> {
            self.retract_calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(())
        }
        async fn is_available(&self) -> bool {
            true
        }
    }

    #[test]
    fn registry_register_get_list() {
        let reg = SinkRegistry::new();
        assert!(reg.is_empty());
        let webui: Arc<dyn Sink> = Arc::new(CountingSink::new("webui_inbox", SinkKind::WebUiInbox));
        let webhook: Arc<dyn Sink> = Arc::new(CountingSink::new("webhook", SinkKind::Webhook));
        assert!(reg.register(Arc::clone(&webui)).is_none());
        assert!(reg.register(Arc::clone(&webhook)).is_none());
        assert_eq!(reg.len(), 2);

        let found = reg.get("webui_inbox").expect("present");
        assert_eq!(found.sink_id(), "webui_inbox");

        let inboxes = reg.list_kind(&SinkKind::WebUiInbox);
        assert_eq!(inboxes.len(), 1);
        assert_eq!(inboxes[0].sink_id(), "webui_inbox");

        // Re-registering returns the previous instance.
        let replaced = reg.register(Arc::new(CountingSink::new(
            "webui_inbox",
            SinkKind::WebUiInbox,
        )));
        assert!(replaced.is_some());
        assert_eq!(reg.len(), 2);
    }

    #[tokio::test]
    async fn registry_deliver_retract_round_trip() {
        let reg = SinkRegistry::new();
        let sink = Arc::new(CountingSink::new("webui_inbox", SinkKind::WebUiInbox));
        reg.register(sink.clone() as Arc<dyn Sink>);
        let notif_id: NotificationId = Uuid::now_v7();
        let delivery = Delivery {
            id: Uuid::now_v7(),
            notification_id: notif_id,
            sink_id: "webui_inbox".to_string(),
            state: DeliveryState::Pending,
            attempts: 0,
            last_attempt_at: None,
            last_error: None,
            external_ref: None,
            delivered_at: None,
            responded_at: None,
            response_payload: None,
        };
        // We need a Notification too; build a minimal one.
        let notif = Notification {
            id: notif_id,
            org_id: "t".to_string(),
            recipient: crate::model::NotificationRecipient::User("u".to_string()),
            kind: crate::model::NotificationKind::General,
            urgency: crate::model::Urgency::Low,
            source: crate::model::NotificationSource::Infrastructure {
                component: "test".to_string(),
            },
            trust: crate::model::Trust::Substrate,
            payload: crate::model::NotificationPayload {
                title: "t".to_string(),
                body: None,
                body_format: ContentFormat::Text,
                attachments: vec![],
                extras: serde_json::Value::Null,
            },
            expect_response: false,
            response_schema: None,
            state: crate::model::NotificationState::Pending,
            created_at: chrono::Utc::now(),
            expires_at: None,
            completed_at: None,
            correlation_id: None,
            idempotency_key: None,
        };
        let _ = sink
            .deliver(&notif, &delivery, &serde_json::Value::Null)
            .await
            .expect("deliver");
        sink.retract(&delivery).await.expect("retract");
        assert_eq!(
            sink.deliver_calls.load(std::sync::atomic::Ordering::SeqCst),
            1
        );
        assert_eq!(
            sink.retract_calls.load(std::sync::atomic::Ordering::SeqCst),
            1
        );
    }
}
