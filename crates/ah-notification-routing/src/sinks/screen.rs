// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The `Screen` sink (Notification-Routing A.10d;
//! `specs/Notification-Routing.md` § Built-in Sinks, § REST Surface →
//! Notification stream): rings or shows a notification on the one live
//! client the user is at, over that client's
//! `GET /api/v1/notifications/stream`.
//!
//! The presence-aware resolver targets it with `sink_config.client_id` (the
//! client whose attention report put the user at that screen) and
//! `ring_secs` (the target's timeout). A client that is not connected to its
//! stream cannot ring, so the delivery is `Unavailable` and the walk moves on
//! at the target's deadline.
//!
//! [`ScreenHub`] keeps, per (organization, user, client), a broadcast
//! channel and the client's open deliveries, so a client that reconnects
//! gets a `snapshot` of what is still ringing or showing.

use crate::model::{
    ContentFormat, Delivery, DeliveryReceipt, Notification, NotificationRecipient,
    SinkCapabilities, SinkKind,
};
use crate::reach::SCREEN_SINK_ID;
use crate::sink::{Sink, SinkError};
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use tokio::sync::broadcast;
use uuid::Uuid;

/// How long a call rings on a screen when the route sets no timeout.
pub const DEFAULT_RING_SECS: u64 = 45;

/// When a ringing delivery stops ringing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ring {
    pub until: DateTime<Utc>,
}

/// One event on a client's notification stream.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum ScreenEvent {
    Delivered {
        notification_id: Uuid,
        delivery_id: Uuid,
        kind: String,
        urgency: String,
        title: String,
        body: String,
        url: String,
        actions: Value,
        /// `Some` while the delivery rings (an urgent call); `None` to show.
        ring: Option<Ring>,
    },
    Retracted {
        notification_id: Uuid,
        delivery_id: Uuid,
        /// `answered_elsewhere`, `declined`, `expired` or `source`.
        reason: String,
    },
}

type ClientKey = (String, String, String);

#[derive(Default)]
struct ClientState {
    tx: Option<broadcast::Sender<ScreenEvent>>,
    open: HashMap<Uuid, ScreenEvent>,
}

/// Per-client channels and open deliveries.
#[derive(Clone, Default)]
pub struct ScreenHub {
    inner: Arc<Mutex<HashMap<ClientKey, ClientState>>>,
}

impl ScreenHub {
    pub fn new() -> Self {
        Self::default()
    }

    fn key(org: &str, user: &str, client: &str) -> ClientKey {
        (org.to_string(), user.to_string(), client.to_string())
    }

    /// Subscribe a client's stream: its open deliveries (the `snapshot`)
    /// and a receiver of what follows.
    pub fn subscribe(
        &self,
        org: &str,
        user: &str,
        client: &str,
    ) -> (Vec<ScreenEvent>, broadcast::Receiver<ScreenEvent>) {
        let mut map = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        let state = map.entry(Self::key(org, user, client)).or_default();
        let tx = state.tx.get_or_insert_with(|| broadcast::channel(64).0);
        let rx = tx.subscribe();
        let mut snapshot: Vec<ScreenEvent> = state.open.values().cloned().collect();
        snapshot.sort_by_key(|e| match e {
            ScreenEvent::Delivered { delivery_id, .. }
            | ScreenEvent::Retracted { delivery_id, .. } => *delivery_id,
        });
        (snapshot, rx)
    }

    /// Send a delivery to a client. Returns false when no stream of that
    /// client is connected.
    pub fn deliver(&self, org: &str, user: &str, client: &str, event: ScreenEvent) -> bool {
        let mut map = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        let Some(state) = map.get_mut(&Self::key(org, user, client)) else {
            return false;
        };
        let Some(tx) = state.tx.as_ref().filter(|tx| tx.receiver_count() > 0) else {
            return false;
        };
        if let ScreenEvent::Delivered { delivery_id, .. } = &event {
            state.open.insert(*delivery_id, event.clone());
        }
        let _ = tx.send(event);
        true
    }

    /// Withdraw a delivery from a client: drop it from the open set and tell
    /// its stream.
    pub fn retract(
        &self,
        org: &str,
        user: &str,
        client: &str,
        notification_id: Uuid,
        delivery_id: Uuid,
        reason: &str,
    ) {
        let mut map = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        let Some(state) = map.get_mut(&Self::key(org, user, client)) else {
            return;
        };
        state.open.remove(&delivery_id);
        if let Some(tx) = &state.tx {
            let _ = tx.send(ScreenEvent::Retracted {
                notification_id,
                delivery_id,
                reason: reason.to_string(),
            });
        }
    }
}

/// The `Screen` sink.
pub struct ScreenSink {
    hub: ScreenHub,
}

impl ScreenSink {
    pub fn new(hub: ScreenHub) -> Self {
        Self { hub }
    }
}

fn kind_name(notif: &Notification) -> String {
    serde_json::to_value(notif.kind)
        .ok()
        .and_then(|v| v.as_str().map(str::to_string))
        .unwrap_or_else(|| format!("{:?}", notif.kind))
}

#[async_trait]
impl Sink for ScreenSink {
    fn sink_id(&self) -> &str {
        SCREEN_SINK_ID
    }

    fn sink_kind(&self) -> SinkKind {
        SinkKind::Screen
    }

    fn capabilities(&self) -> SinkCapabilities {
        SinkCapabilities {
            supports_rich_content: true,
            supports_attachments: false,
            supports_interactive_response: true,
            supports_retraction: true,
            max_payload_bytes: None,
            content_formats: vec![ContentFormat::Text, ContentFormat::Markdown],
        }
    }

    async fn deliver(
        &self,
        notif: &Notification,
        delivery: &Delivery,
        sink_config: &Value,
    ) -> Result<DeliveryReceipt, SinkError> {
        let NotificationRecipient::User(user) = &notif.recipient else {
            return Err(SinkError::Rejected(
                "a screen belongs to a user".to_string(),
            ));
        };
        let client = sink_config.get("client_id").and_then(Value::as_str).ok_or_else(|| {
            SinkError::Rejected("screen delivery needs sink_config.client_id".to_string())
        })?;
        // An expect_response notification rings for the target's timeout;
        // anything else is shown without ringing.
        let ring = notif.expect_response.then(|| {
            let secs = sink_config
                .get("ring_secs")
                .and_then(Value::as_u64)
                .unwrap_or(DEFAULT_RING_SECS);
            Ring {
                until: Utc::now()
                    + chrono::Duration::seconds(i64::try_from(secs).unwrap_or(i64::MAX / 2)),
            }
        });
        let id = notif.id.to_string();
        let url = sink_config
            .get("url_template")
            .and_then(Value::as_str)
            .map(|t| t.replace("{id}", &id))
            .unwrap_or_else(|| format!("/?notification={id}"));
        let event = ScreenEvent::Delivered {
            notification_id: notif.id,
            delivery_id: delivery.id,
            kind: kind_name(notif),
            urgency: format!("{:?}", notif.urgency).to_lowercase(),
            title: notif.payload.title.clone(),
            body: notif.payload.body.clone().unwrap_or_default(),
            url,
            actions: notif.payload.extras.get("actions").cloned().unwrap_or(Value::Null),
            ring,
        };
        if !self.hub.deliver(&notif.org_id, user, client, event) {
            return Err(SinkError::Unavailable(format!(
                "client {client} has no open notification stream"
            )));
        }
        Ok(DeliveryReceipt {
            external_ref: Some(
                json!({ "org_id": notif.org_id, "user_id": user, "client_id": client }).to_string(),
            ),
            inline_response: None,
        })
    }

    async fn retract(&self, delivery: &Delivery) -> Result<(), SinkError> {
        let Some(reference) = delivery.external_ref.as_deref() else {
            return Ok(());
        };
        let r: Value = serde_json::from_str(reference)
            .map_err(|e| SinkError::Internal(format!("bad screen external_ref: {e}")))?;
        let field =
            |name: &str| r.get(name).and_then(Value::as_str).unwrap_or_default().to_string();
        self.hub.retract(
            &field("org_id"),
            &field("user_id"),
            &field("client_id"),
            delivery.notification_id,
            delivery.id,
            "answered_elsewhere",
        );
        Ok(())
    }

    async fn is_available(&self) -> bool {
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn delivered(n: Uuid, d: Uuid) -> ScreenEvent {
        ScreenEvent::Delivered {
            notification_id: n,
            delivery_id: d,
            kind: "UrgentCall".into(),
            urgency: "high".into(),
            title: "t".into(),
            body: "b".into(),
            url: "/".into(),
            actions: Value::Null,
            ring: None,
        }
    }

    #[test]
    fn delivery_needs_a_connected_stream_and_reaches_only_that_client() {
        let hub = ScreenHub::new();
        let (n, d) = (Uuid::now_v7(), Uuid::now_v7());
        assert!(
            !hub.deliver("o", "u", "tab-1", delivered(n, d)),
            "nobody connected"
        );
        let (_snap, mut rx1) = hub.subscribe("o", "u", "tab-1");
        let (_snap2, mut rx2) = hub.subscribe("o", "u", "tab-2");
        assert!(hub.deliver("o", "u", "tab-1", delivered(n, d)));
        assert_eq!(rx1.try_recv().unwrap(), delivered(n, d));
        assert!(rx2.try_recv().is_err());
    }

    #[test]
    fn reconnecting_client_gets_open_deliveries_and_retraction_clears_them() {
        let hub = ScreenHub::new();
        let (n, d) = (Uuid::now_v7(), Uuid::now_v7());
        let (_s, rx) = hub.subscribe("o", "u", "tab");
        assert!(hub.deliver("o", "u", "tab", delivered(n, d)));
        drop(rx);
        let (snapshot, mut rx) = hub.subscribe("o", "u", "tab");
        assert_eq!(snapshot, vec![delivered(n, d)]);
        hub.retract("o", "u", "tab", n, d, "answered_elsewhere");
        assert!(
            matches!(rx.try_recv().unwrap(), ScreenEvent::Retracted { reason, .. } if reason == "answered_elsewhere")
        );
        assert!(hub.subscribe("o", "u", "tab").0.is_empty());
    }
}
