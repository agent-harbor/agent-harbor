// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Communication channel abstraction for Agent Harbor.
//!
//! Defines the `CommunicationChannel` trait and supporting types.
//! See `specs/Public/Communication-Channels.md`.

use serde::{Deserialize, Serialize};
use std::fmt;
use tracing::{info, warn};

/// Message urgency levels for routing decisions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum Urgency {
    /// Informational only (task progress, status updates)
    Low,
    /// Actionable but not time-sensitive (review requests, suggestions)
    Normal,
    /// Needs attention soon (errors, blocking issues)
    High,
    /// Immediate attention required (security alerts, critical failures)
    Critical,
}

/// Capabilities declared by a communication channel.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ChannelCapabilities {
    /// Supports rich content (markdown, images, code blocks)
    pub rich_content: bool,
    /// Supports real-time bidirectional communication
    pub real_time: bool,
    /// Supports threaded conversations
    pub threading: bool,
    /// Supports file attachments
    pub file_attachments: bool,
}

/// A message to be sent through a communication channel.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChannelMessage {
    /// Message content (plain text or markdown depending on channel capabilities)
    pub content: String,
    /// Message urgency for routing
    pub urgency: Urgency,
    /// Optional title/subject
    pub title: Option<String>,
    /// Optional category for filtering (e.g., "task_complete", "error", "feedback_request")
    pub category: Option<String>,
}

/// Status of a communication channel.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ChannelStatus {
    /// Channel is connected and ready
    Connected,
    /// Channel is configured but not currently connected
    Disconnected,
    /// Channel configuration is invalid
    Error(String),
}

impl fmt::Display for ChannelStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Connected => write!(f, "connected"),
            Self::Disconnected => write!(f, "disconnected"),
            Self::Error(e) => write!(f, "error: {e}"),
        }
    }
}

/// Abstract communication channel interface.
///
/// Each channel implementation handles a specific transport (CLI, Slack, email, etc.).
/// The Manager Agent and ChannelRouter use this trait to send messages without
/// knowing the transport details.
pub trait CommunicationChannel: Send + Sync {
    /// Channel type identifier (e.g., "cli", "slack", "email")
    fn channel_type(&self) -> &str;

    /// Declared capabilities of this channel.
    fn capabilities(&self) -> ChannelCapabilities;

    /// Current connection status.
    fn status(&self) -> ChannelStatus;

    /// Send a message through the channel.
    fn send(&self, message: &ChannelMessage) -> Result<(), String>;
}

/// CLI channel -- the built-in default channel using stdout/stderr.
pub struct CliChannel;

impl CommunicationChannel for CliChannel {
    fn channel_type(&self) -> &str {
        "cli"
    }

    fn capabilities(&self) -> ChannelCapabilities {
        ChannelCapabilities {
            rich_content: true, // Terminal supports ANSI + markdown rendering
            real_time: true,
            threading: false,
            file_attachments: false,
        }
    }

    fn status(&self) -> ChannelStatus {
        ChannelStatus::Connected // CLI is always available
    }

    fn send(&self, message: &ChannelMessage) -> Result<(), String> {
        if let Some(ref title) = message.title {
            warn!(urgency = ?message.urgency, "{title}");
        }
        info!("{}", message.content);
        Ok(())
    }
}

/// Routes messages to appropriate channels based on urgency and preferences.
pub struct ChannelRouter {
    channels: Vec<Box<dyn CommunicationChannel>>,
}

impl ChannelRouter {
    /// Create a new router with the given channels.
    pub fn new(channels: Vec<Box<dyn CommunicationChannel>>) -> Self {
        Self { channels }
    }

    /// Create a router from the channel registry, constructing channels from stored config.
    pub fn from_registry(registry: &crate::channel_registry::ChannelRegistry) -> Self {
        let mut channels: Vec<Box<dyn CommunicationChannel>> = vec![Box::new(CliChannel)];

        if let Some(slack_config) = registry.channels.get("slack") {
            if let Ok(slack) = crate::slack_channel::SlackChannel::from_config(&slack_config.config)
            {
                channels.push(Box::new(slack));
            }
        }

        if let Some(telegram_config) = registry.channels.get("telegram") {
            if let Ok(telegram) =
                crate::telegram_channel::TelegramChannel::from_config(&telegram_config.config)
            {
                channels.push(Box::new(telegram));
            }
        }

        if let Some(email_config) = registry.channels.get("email") {
            if let Ok(email) = crate::email_channel::EmailChannel::from_config(&email_config.config)
            {
                channels.push(Box::new(email));
            }
        }

        Self::new(channels)
    }

    /// Create a router with just the CLI channel.
    pub fn cli_only() -> Self {
        Self::new(vec![Box::new(CliChannel)])
    }

    /// Route a message to the most appropriate channel.
    ///
    /// For Critical urgency, sends to ALL connected channels.
    /// For other urgencies, sends to the first connected channel that supports the content.
    pub fn route(&self, message: &ChannelMessage) -> Result<(), String> {
        let connected: Vec<&dyn CommunicationChannel> = self
            .channels
            .iter()
            .filter(|c| c.status() == ChannelStatus::Connected)
            .map(|c| c.as_ref())
            .collect();

        if connected.is_empty() {
            return Err("No connected channels available".to_string());
        }

        if message.urgency == Urgency::Critical {
            // Critical messages go to ALL channels
            let mut last_err = None;
            for channel in &connected {
                if let Err(e) = channel.send(message) {
                    last_err = Some(e);
                }
            }
            if let Some(e) = last_err {
                return Err(e);
            }
        } else {
            // Normal messages go to the first suitable channel
            connected[0].send(message)?;
        }

        Ok(())
    }

    /// List all registered channels with their status.
    pub fn list_channels(&self) -> Vec<(&str, ChannelStatus, ChannelCapabilities)> {
        self.channels
            .iter()
            .map(|c| (c.channel_type(), c.status(), c.capabilities()))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    /// A mock channel that records sent messages in a shared `Arc<Mutex<Vec>>`.
    ///
    /// The `Arc` is cloned before moving the mock into the router, so the test
    /// retains a handle to inspect delivered messages without unsafe code.
    struct MockChannel {
        channel_type: String,
        channel_status: ChannelStatus,
        sent: Arc<Mutex<Vec<ChannelMessage>>>,
    }

    impl MockChannel {
        fn new(
            channel_type: &str,
            status: ChannelStatus,
            sent: Arc<Mutex<Vec<ChannelMessage>>>,
        ) -> Self {
            Self {
                channel_type: channel_type.to_string(),
                channel_status: status,
                sent,
            }
        }
    }

    impl CommunicationChannel for MockChannel {
        fn channel_type(&self) -> &str {
            &self.channel_type
        }
        fn capabilities(&self) -> ChannelCapabilities {
            ChannelCapabilities::default()
        }
        fn status(&self) -> ChannelStatus {
            self.channel_status.clone()
        }
        fn send(&self, message: &ChannelMessage) -> Result<(), String> {
            self.sent.lock().unwrap().push(message.clone());
            Ok(())
        }
    }

    #[test]
    fn test_cli_channel_capabilities() {
        let cli = CliChannel;
        let caps = cli.capabilities();
        assert!(caps.rich_content);
        assert!(caps.real_time);
        assert!(!caps.threading);
        assert!(!caps.file_attachments);
        assert_eq!(cli.status(), ChannelStatus::Connected);
        assert_eq!(cli.channel_type(), "cli");
    }

    #[test]
    fn test_channel_router_critical_all_channels() {
        let sent1 = Arc::new(Mutex::new(Vec::new()));
        let sent2 = Arc::new(Mutex::new(Vec::new()));

        let ch1 = MockChannel::new("mock1", ChannelStatus::Connected, Arc::clone(&sent1));
        let ch2 = MockChannel::new("mock2", ChannelStatus::Connected, Arc::clone(&sent2));

        let router = ChannelRouter::new(vec![Box::new(ch1), Box::new(ch2)]);

        let msg = ChannelMessage {
            content: "Critical alert".to_string(),
            urgency: Urgency::Critical,
            title: None,
            category: None,
        };

        router.route(&msg).unwrap();

        // Both channels should receive the message
        assert_eq!(sent1.lock().unwrap().len(), 1);
        assert_eq!(sent2.lock().unwrap().len(), 1);
    }

    #[test]
    fn test_channel_router_normal_first_channel() {
        let sent1 = Arc::new(Mutex::new(Vec::new()));
        let sent2 = Arc::new(Mutex::new(Vec::new()));

        let ch1 = MockChannel::new("mock1", ChannelStatus::Connected, Arc::clone(&sent1));
        let ch2 = MockChannel::new("mock2", ChannelStatus::Connected, Arc::clone(&sent2));

        let router = ChannelRouter::new(vec![Box::new(ch1), Box::new(ch2)]);

        let msg = ChannelMessage {
            content: "Normal update".to_string(),
            urgency: Urgency::Normal,
            title: None,
            category: None,
        };

        router.route(&msg).unwrap();

        // Only first channel should receive
        assert_eq!(sent1.lock().unwrap().len(), 1);
        assert_eq!(sent2.lock().unwrap().len(), 0);
    }

    #[test]
    fn test_channel_router_skips_disconnected() {
        let sent1 = Arc::new(Mutex::new(Vec::new()));
        let sent2 = Arc::new(Mutex::new(Vec::new()));

        let ch1 = MockChannel::new(
            "disconnected",
            ChannelStatus::Disconnected,
            Arc::clone(&sent1),
        );
        let ch2 = MockChannel::new("connected", ChannelStatus::Connected, Arc::clone(&sent2));

        let router = ChannelRouter::new(vec![Box::new(ch1), Box::new(ch2)]);

        let msg = ChannelMessage {
            content: "test".to_string(),
            urgency: Urgency::Normal,
            title: None,
            category: None,
        };

        router.route(&msg).unwrap();

        assert_eq!(sent1.lock().unwrap().len(), 0);
        assert_eq!(sent2.lock().unwrap().len(), 1);
    }

    #[test]
    fn test_channel_router_no_channels_error() {
        let sent = Arc::new(Mutex::new(Vec::new()));
        let router = ChannelRouter::new(vec![Box::new(MockChannel::new(
            "down",
            ChannelStatus::Disconnected,
            sent,
        ))]);

        let msg = ChannelMessage {
            content: "test".to_string(),
            urgency: Urgency::Normal,
            title: None,
            category: None,
        };

        assert!(router.route(&msg).is_err());
    }

    #[test]
    fn test_channel_router_list_channels() {
        let s1 = Arc::new(Mutex::new(Vec::new()));
        let s2 = Arc::new(Mutex::new(Vec::new()));

        let router = ChannelRouter::new(vec![
            Box::new(MockChannel::new("slack", ChannelStatus::Connected, s1)),
            Box::new(MockChannel::new("email", ChannelStatus::Disconnected, s2)),
        ]);

        let channels = router.list_channels();
        assert_eq!(channels.len(), 2);
        assert_eq!(channels[0].0, "slack");
        assert_eq!(channels[0].1, ChannelStatus::Connected);
        assert_eq!(channels[1].0, "email");
        assert_eq!(channels[1].1, ChannelStatus::Disconnected);
    }

    #[test]
    fn test_urgency_ordering() {
        assert!(Urgency::Low < Urgency::Normal);
        assert!(Urgency::Normal < Urgency::High);
        assert!(Urgency::High < Urgency::Critical);
    }

    #[test]
    fn test_channel_status_display() {
        assert_eq!(ChannelStatus::Connected.to_string(), "connected");
        assert_eq!(ChannelStatus::Disconnected.to_string(), "disconnected");
        assert_eq!(
            ChannelStatus::Error("bad config".to_string()).to_string(),
            "error: bad config"
        );
    }

    #[test]
    fn test_cli_only_router() {
        let router = ChannelRouter::cli_only();
        let channels = router.list_channels();
        assert_eq!(channels.len(), 1);
        assert_eq!(channels[0].0, "cli");
        assert_eq!(channels[0].1, ChannelStatus::Connected);
    }
}
