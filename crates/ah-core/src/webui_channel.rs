// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! WebUI communication channel via tokio broadcast.
//!
//! Pushes notifications to connected browser clients through a broadcast sender.
//! The actual SSE endpoint that subscribes to this broadcast is in ah-rest-server.

use crate::communication::{
    ChannelCapabilities, ChannelError, ChannelMessage, ChannelStatus, CommunicationChannel,
    MessageId,
};
use serde::{Deserialize, Serialize};
use tokio::sync::broadcast;

/// A notification event for WebUI clients.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Notification {
    pub urgency: String,
    pub title: Option<String>,
    pub content: String,
    pub category: Option<String>,
    pub timestamp: String,
}

impl From<&ChannelMessage> for Notification {
    fn from(msg: &ChannelMessage) -> Self {
        Self {
            urgency: format!("{:?}", msg.urgency),
            title: msg.title.clone(),
            content: msg.content.clone(),
            category: msg.category.clone(),
            timestamp: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs().to_string())
                .unwrap_or_default(),
        }
    }
}

/// WebUI channel that broadcasts notifications to connected SSE clients.
pub struct WebUiChannel {
    sender: broadcast::Sender<Notification>,
}

impl WebUiChannel {
    /// Create a new WebUI channel with the given broadcast sender.
    pub fn new(sender: broadcast::Sender<Notification>) -> Self {
        Self { sender }
    }

    /// Create a new channel with a default broadcast capacity.
    pub fn with_capacity(capacity: usize) -> (Self, broadcast::Receiver<Notification>) {
        let (sender, receiver) = broadcast::channel(capacity);
        (Self { sender }, receiver)
    }

    /// Get a new receiver for this channel's broadcast.
    pub fn subscribe(&self) -> broadcast::Receiver<Notification> {
        self.sender.subscribe()
    }
}

impl CommunicationChannel for WebUiChannel {
    fn channel_type(&self) -> &str {
        "webui"
    }

    fn capabilities(&self) -> ChannelCapabilities {
        // The full feedback renderer: attachments, annotation, custom-form
        // iframes and variant comparison (specs/Communication-Channels.md).
        crate::communication::builtin_channel_capabilities(
            crate::communication::builtin_channel::WEBUI,
        )
        .expect("the WebUI is a built-in channel")
    }

    fn status(&self) -> ChannelStatus {
        // WebUI is "connected" if there are active receivers
        if self.sender.receiver_count() > 0 {
            ChannelStatus::Connected
        } else {
            ChannelStatus::Disconnected
        }
    }

    fn send(&self, message: &ChannelMessage) -> Result<MessageId, ChannelError> {
        let notification = Notification::from(message);
        // send() returns Err only if there are no receivers — not a real error
        let _ = self.sender.send(notification);
        Ok(message.id.clone())
    }
}

impl std::fmt::Debug for WebUiChannel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WebUiChannel")
            .field("receivers", &self.sender.receiver_count())
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::communication::Urgency;

    #[test]
    #[serial_test::parallel(env)]
    fn test_webui_notification_from_message() {
        let msg = ChannelMessage {
            id: MessageId::new(),
            content: "Task completed".to_string(),
            urgency: Urgency::Normal,
            title: Some("Build Result".to_string()),
            category: Some("task_complete".to_string()),
            conversation: None,
        };

        let notification = Notification::from(&msg);
        assert_eq!(notification.urgency, "Normal");
        assert_eq!(notification.title.as_deref(), Some("Build Result"));
        assert_eq!(notification.content, "Task completed");
        assert_eq!(notification.category.as_deref(), Some("task_complete"));
        assert!(!notification.timestamp.is_empty());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_webui_broadcast_send_receive() {
        let (channel, mut receiver) = WebUiChannel::with_capacity(16);

        let msg = ChannelMessage {
            id: MessageId::new(),
            content: "Hello WebUI".to_string(),
            urgency: Urgency::High,
            title: None,
            category: None,
            conversation: None,
        };

        channel.send(&msg).unwrap();

        let notification = receiver.try_recv().unwrap();
        assert_eq!(notification.content, "Hello WebUI");
        assert_eq!(notification.urgency, "High");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_webui_status_with_receivers() {
        let (channel, _receiver) = WebUiChannel::with_capacity(16);
        assert_eq!(channel.status(), ChannelStatus::Connected);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_webui_status_no_receivers() {
        let (sender, _) = broadcast::channel::<Notification>(16);
        let channel = WebUiChannel::new(sender);
        // No receivers held — should be Disconnected
        assert_eq!(channel.status(), ChannelStatus::Disconnected);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_webui_send_no_receivers_ok() {
        let (sender, _) = broadcast::channel::<Notification>(16);
        let channel = WebUiChannel::new(sender);
        // send() should not fail even with no receivers
        assert!(
            channel
                .send(&ChannelMessage {
                    id: MessageId::new(),
                    content: "nobody listening".to_string(),
                    urgency: Urgency::Low,
                    title: None,
                    category: None,
                    conversation: None,
                })
                .is_ok()
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_webui_capabilities() {
        let (channel, _receiver) = WebUiChannel::with_capacity(16);
        let caps = channel.capabilities();
        assert!(caps.rich_content);
        assert!(caps.real_time);
        assert!(!caps.threading);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_webui_multiple_receivers() {
        let (channel, mut recv1) = WebUiChannel::with_capacity(16);
        let mut recv2 = channel.subscribe();

        let msg = ChannelMessage {
            id: MessageId::new(),
            content: "broadcast".to_string(),
            urgency: Urgency::Normal,
            title: None,
            category: None,
            conversation: None,
        };

        channel.send(&msg).unwrap();

        assert_eq!(recv1.try_recv().unwrap().content, "broadcast");
        assert_eq!(recv2.try_recv().unwrap().content, "broadcast");
    }
}
