// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The rest-server half of Notification-Routing A.10b: the pieces of the
//! reach order that need what only the server holds.
//!
//! * [`CommunicationChannelSink`] — `specs/Notification-Routing.md`
//!   § Built-in Sinks, `CommunicationChannel(*)`: one sink per connected
//!   chat channel type (Telegram, Slack, …), sending through the server's
//!   shared [`ChannelRouter`] and retracting through the channel's own
//!   `retract` where it has one. It lives here rather than in
//!   `ah-notification-routing` because that crate does not depend on
//!   `ah-core`, where the channels are.
//! * [`BindingChannelPresence`] — the chat half of whereabouts: the channel
//!   the user last wrote from, from `chat_user_bindings.last_seen_at`
//!   (`specs/External-Conversation-Routing.md`).

use ah_core::communication::{
    ChannelMessage, ChannelReceipt, ChannelRouter, MessageId, Urgency as ChannelUrgency,
};
use ah_notification_routing::{
    CHANNEL_SINK_PREFIX, ChannelPresence, ContentFormat, Delivery, DeliveryReceipt, Notification,
    Sink, SinkCapabilities, SinkError, SinkKind, Urgency,
};
use async_trait::async_trait;
use std::sync::Arc;

/// A sink delivering to one chat channel type through the shared router.
pub struct CommunicationChannelSink {
    router: Arc<ChannelRouter>,
    channel_type: String,
    sink_id: String,
}

impl CommunicationChannelSink {
    pub fn new(router: Arc<ChannelRouter>, channel_type: impl Into<String>) -> Self {
        let channel_type = channel_type.into();
        Self {
            sink_id: format!("{CHANNEL_SINK_PREFIX}{channel_type}"),
            router,
            channel_type,
        }
    }
}

fn channel_urgency(urgency: Urgency) -> ChannelUrgency {
    match urgency {
        Urgency::Low => ChannelUrgency::Low,
        Urgency::Medium => ChannelUrgency::Normal,
        Urgency::High => ChannelUrgency::High,
        Urgency::Critical => ChannelUrgency::Critical,
    }
}

/// The message text: the body, and the WebUI link the notification opens
/// (a route's `url_template`, else the notification's inbox entry).
fn message_text(notif: &Notification, sink_config: &serde_json::Value) -> String {
    let id = notif.id.to_string();
    let link = sink_config
        .get("url_template")
        .and_then(serde_json::Value::as_str)
        .map(|t| t.replace("{id}", &id))
        .unwrap_or_else(|| format!("/?notification={id}"));
    let mut text = notif.payload.body.clone().unwrap_or_default();
    if !text.is_empty() {
        text.push_str("\n\n");
    }
    text.push_str(&link);
    text
}

#[async_trait]
impl Sink for CommunicationChannelSink {
    fn sink_id(&self) -> &str {
        &self.sink_id
    }

    fn sink_kind(&self) -> SinkKind {
        SinkKind::CommunicationChannel(self.channel_type.clone())
    }

    fn capabilities(&self) -> SinkCapabilities {
        let caps = self.router.capabilities_of(&self.channel_type);
        SinkCapabilities {
            supports_rich_content: caps.as_ref().is_some_and(|c| c.rich_content),
            supports_attachments: false,
            supports_interactive_response: false,
            supports_retraction: true,
            max_payload_bytes: None,
            content_formats: vec![ContentFormat::Text],
        }
    }

    async fn deliver(
        &self,
        notif: &Notification,
        _delivery: &Delivery,
        sink_config: &serde_json::Value,
    ) -> Result<DeliveryReceipt, SinkError> {
        let message = ChannelMessage {
            id: MessageId::new(),
            content: message_text(notif, sink_config),
            urgency: channel_urgency(notif.urgency),
            title: Some(notif.payload.title.clone()),
            category: Some(format!("{:?}", notif.kind)),
            conversation: None,
        };
        let router = self.router.clone();
        let channel_type = self.channel_type.clone();
        // Channel sends are blocking calls into the platform client.
        let receipt =
            tokio::task::spawn_blocking(move || router.deliver_to_channel(&channel_type, &message))
                .await
                .map_err(|e| SinkError::Internal(format!("channel send task failed: {e}")))?
                .map_err(|e| {
                    if e.is_transient() {
                        SinkError::Transient(e.to_string())
                    } else {
                        SinkError::Unavailable(e.to_string())
                    }
                })?;
        let external_ref =
            serde_json::to_string(&receipt).map_err(|e| SinkError::Internal(e.to_string()))?;
        Ok(DeliveryReceipt {
            external_ref: Some(external_ref),
            inline_response: None,
        })
    }

    async fn retract(&self, delivery: &Delivery) -> Result<(), SinkError> {
        let Some(reference) = delivery.external_ref.as_deref() else {
            return Ok(());
        };
        let receipt: ChannelReceipt = serde_json::from_str(reference)
            .map_err(|e| SinkError::Internal(format!("bad channel receipt: {e}")))?;
        let router = self.router.clone();
        let channel_type = self.channel_type.clone();
        let outcome =
            tokio::task::spawn_blocking(move || router.retract_on_channel(&channel_type, &receipt))
                .await
                .map_err(|e| SinkError::Internal(format!("channel retract task failed: {e}")))?;
        if let Err(err) = outcome {
            // Best effort (spec § Retraction semantics): a channel that cannot
            // delete leaves the message; the inbox state still moves on.
            tracing::info!(channel = %self.channel_type, %err, "channel could not retract the delivery");
        }
        Ok(())
    }

    async fn is_available(&self) -> bool {
        self.router.capabilities_of(&self.channel_type).is_some()
    }
}

/// Register one [`CommunicationChannelSink`] per connected channel type of
/// `router` other than the CLI.
pub fn register_channel_sinks(
    router: &Arc<ChannelRouter>,
    registry: &ah_notification_routing::SinkRegistry,
) {
    let types: Vec<String> = router
        .list_channels()
        .into_iter()
        .map(|(channel_type, _, _)| channel_type.to_string())
        .filter(|t| t != "cli")
        .collect();
    for channel_type in types {
        registry.register(
            Arc::new(CommunicationChannelSink::new(router.clone(), channel_type)) as Arc<dyn Sink>,
        );
    }
}

/// The chat channel a user last wrote from, from `chat_user_bindings`.
pub struct BindingChannelPresence {
    bindings: Arc<ah_bot_manager::ChatBindingStore>,
}

impl BindingChannelPresence {
    /// `bindings` must be the background (worker-role) store: the escalation
    /// sweep runs outside any request.
    pub fn new(bindings: Arc<ah_bot_manager::ChatBindingStore>) -> Self {
        Self { bindings }
    }
}

#[async_trait]
impl ChannelPresence for BindingChannelPresence {
    async fn last_seen_channel(&self, org_id: &str, user_id: &str) -> Option<String> {
        let rows = match self.bindings.list_for_user(user_id, None, Some(org_id)).await {
            Ok(rows) => rows,
            Err(err) => {
                tracing::warn!(%err, "cannot read chat bindings for presence");
                return None;
            }
        };
        rows.into_iter()
            .filter(|b| b.revoked_at.is_none())
            .filter_map(|b| b.last_seen_at.clone().map(|seen| (seen, b.channel_type)))
            // RFC 3339 timestamps of one format sort in time order.
            .max_by(|a, b| a.0.cmp(&b.0))
            .map(|(_, channel_type)| channel_type)
    }

    async fn primary_channel(&self, _org_id: &str, _user_id: &str) -> Option<String> {
        // No per-user primary-channel preference is stored yet; a reach order
        // naming `primary_channel` skips it until one is.
        None
    }
}
