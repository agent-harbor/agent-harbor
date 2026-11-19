// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The [`WebUiInboxSink`] — the default A.2 sink that simply ensures
//! the [`Notification`] + [`Delivery`] rows are queryable via the
//! `/api/v1/notifications` REST surface.
//!
//! Because the notification + delivery rows are already persisted by
//! the router *before* it calls `Sink::deliver`, this sink's `deliver`
//! is effectively a no-op — it returns a receipt whose `external_ref`
//! is the delivery id (so the WebUI can deep-link to the row).  The
//! router then transitions the delivery's state to
//! [`DeliveryState::Delivered`](crate::model::DeliveryState::Delivered).
//!
//! `retract()` is a no-op for now — the WebUI just reads the state
//! machine, so superseded deliveries surface naturally via the parent
//! notification's state.  Full retraction semantics (edit-message
//! sinks like Slack) land in A.6.

use crate::model::{
    ContentFormat, Delivery, DeliveryReceipt, Notification, SinkCapabilities, SinkKind,
};
use crate::sink::{Sink, SinkError};
use crate::store::NotificationStore;
use async_trait::async_trait;
use std::sync::Arc;

/// Canonical `sink_id` used across the registry, the routes table, and
/// `notification_deliveries.sink_id`.  Single instance per server.
pub const WEBUI_INBOX_SINK_ID: &str = "webui_inbox";

/// Default sink: writes the notification + delivery to the DB so the
/// WebUI inbox can list and acknowledge it.
#[derive(Clone)]
pub struct WebUiInboxSink {
    /// Shared handle to the persistence store.  The sink doesn't write
    /// directly — the router has already persisted the notification +
    /// delivery before `deliver()` runs — but holding the store lets
    /// `is_available()` probe DB reachability with a lightweight query.
    store: Arc<NotificationStore>,
}

impl WebUiInboxSink {
    pub fn new(store: Arc<NotificationStore>) -> Self {
        Self { store }
    }
}

#[async_trait]
impl Sink for WebUiInboxSink {
    fn sink_id(&self) -> &str {
        WEBUI_INBOX_SINK_ID
    }

    fn sink_kind(&self) -> SinkKind {
        SinkKind::WebUiInbox
    }

    fn capabilities(&self) -> SinkCapabilities {
        SinkCapabilities {
            supports_rich_content: true,
            supports_attachments: true,
            // The WebUI can collect responses in-place (forms, buttons);
            // A.6 wires the /respond endpoint that closes the loop.
            supports_interactive_response: true,
            supports_retraction: true,
            // No hard cap — the WebUI scrolls.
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
        _notif: &Notification,
        delivery: &Delivery,
        _sink_config: &serde_json::Value,
    ) -> Result<DeliveryReceipt, SinkError> {
        // The notification + delivery rows are already persisted by the
        // router; this sink only needs to assert that they exist and
        // return a receipt with the delivery id so the WebUI has a
        // stable deep-link target.  `sink_config` is ignored — the WebUI
        // inbox has no per-route knobs at this layer.
        Ok(DeliveryReceipt {
            external_ref: Some(delivery.id.to_string()),
            ..DeliveryReceipt::default()
        })
    }

    async fn retract(&self, _delivery: &Delivery) -> Result<(), SinkError> {
        // No-op for A.2 — the WebUI surfaces supersession via the state
        // machine.  Full retract (edit/strikethrough) lands in A.6.
        Ok(())
    }

    async fn is_available(&self) -> bool {
        // Cheapest possible reachability probe — a 1-row SELECT against the
        // database the inbox is in.  If the SQLite file (or, in the
        // single-owner PostgreSQL mode, the hub's PostgreSQL) went away we
        // want is_available to flip false; if it's reachable, the sink is
        // "available".
        self.store.inbox_is_reachable().await
    }
}

// ============================================================================
// Tests — keep narrow: a deeper E2E test lives in ah-rest-server's
// notification_inbox.rs integration test.
// ============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{
        DeliveryState, NotificationKind, NotificationPayload, NotificationRecipient,
        NotificationSource, NotificationState, Urgency,
    };
    use chrono::Utc;
    use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
    use std::str::FromStr;
    use tempfile::TempDir;
    use uuid::Uuid;

    async fn fresh_store() -> (Arc<NotificationStore>, TempDir) {
        let tmp = tempfile::tempdir().expect("tempdir");
        let path = tmp.path().join("nr.sqlite");
        let url = format!("sqlite:{}", path.display());
        let options = SqliteConnectOptions::from_str(&url).expect("parse").create_if_missing(true);
        let pool = SqlitePoolOptions::new()
            .max_connections(2)
            .connect_with(options)
            .await
            .expect("pool");
        let store = Arc::new(NotificationStore::new(pool));
        store.run_migrations().await.expect("migrate");
        (store, tmp)
    }

    fn sample_notification(tenant: &str) -> Notification {
        Notification {
            id: Uuid::now_v7(),
            org_id: tenant.to_string(),
            recipient: NotificationRecipient::User("user-1".to_string()),
            kind: NotificationKind::TaskCompletion,
            urgency: Urgency::Medium,
            source: NotificationSource::Infrastructure {
                component: "test".to_string(),
            },
            trust: crate::model::Trust::Substrate,
            payload: NotificationPayload {
                title: "Hello".to_string(),
                body: Some("world".to_string()),
                body_format: ContentFormat::Markdown,
                attachments: vec![],
                extras: serde_json::Value::Null,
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

    #[tokio::test]
    async fn deliver_returns_receipt_pointing_at_delivery_id() {
        let (store, _tmp) = fresh_store().await;
        let sink = WebUiInboxSink::new(store);
        let notif = sample_notification("t");
        let delivery = Delivery {
            id: Uuid::now_v7(),
            notification_id: notif.id,
            sink_id: WEBUI_INBOX_SINK_ID.to_string(),
            state: DeliveryState::Pending,
            attempts: 0,
            last_attempt_at: None,
            last_error: None,
            external_ref: None,
            delivered_at: None,
            responded_at: None,
            response_payload: None,
        };
        let receipt = sink
            .deliver(&notif, &delivery, &serde_json::Value::Null)
            .await
            .expect("deliver");
        assert_eq!(
            receipt.external_ref.as_deref(),
            Some(delivery.id.to_string()).as_deref()
        );
    }

    #[tokio::test]
    async fn is_available_when_store_reachable() {
        let (store, _tmp) = fresh_store().await;
        let sink = WebUiInboxSink::new(store);
        assert!(sink.is_available().await);
    }

    #[tokio::test]
    async fn capabilities_match_spec() {
        let (store, _tmp) = fresh_store().await;
        let sink = WebUiInboxSink::new(store);
        let caps = sink.capabilities();
        assert!(caps.supports_rich_content);
        assert!(caps.supports_attachments);
        assert!(caps.supports_interactive_response);
        assert!(caps.supports_retraction);
        assert!(caps.content_formats.contains(&ContentFormat::Markdown));
        assert!(caps.content_formats.contains(&ContentFormat::Html));
        assert!(caps.content_formats.contains(&ContentFormat::Text));
    }
}
