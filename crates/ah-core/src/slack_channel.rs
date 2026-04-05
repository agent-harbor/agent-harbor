// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Slack communication channel via Incoming Webhooks.

use crate::communication::{
    ChannelCapabilities, ChannelError, ChannelMessage, ChannelStatus, CommunicationChannel,
    MessageId, Urgency,
};
use serde_json::json;

/// Slack channel that sends messages via Incoming Webhooks.
pub struct SlackChannel {
    webhook_url: String,
    client: reqwest::Client,
}

impl SlackChannel {
    /// Create a new Slack channel with the given webhook URL.
    pub fn new(webhook_url: String) -> Self {
        Self {
            webhook_url,
            client: reqwest::Client::new(),
        }
    }

    /// Create from channel registry config.
    pub fn from_config(config: &std::collections::HashMap<String, String>) -> Result<Self, String> {
        let webhook_url = config
            .get("webhook_url")
            .ok_or("Missing 'webhook_url' in Slack channel config")?
            .clone();
        Ok(Self::new(webhook_url))
    }

    /// Format a message as a Slack webhook payload.
    pub fn format_payload(message: &ChannelMessage) -> serde_json::Value {
        let color = match message.urgency {
            Urgency::Critical => "#dc3545", // red
            Urgency::High => "#ffc107",     // yellow
            Urgency::Normal => "#28a745",   // green
            Urgency::Low => "#6c757d",      // gray
        };

        let mut text = String::new();
        if let Some(ref title) = message.title {
            text.push_str(&format!("*{}*\n", title));
        }
        text.push_str(&message.content);

        json!({
            "text": text,
            "attachments": [{
                "color": color,
                "fields": [
                    {
                        "title": "Urgency",
                        "value": format!("{:?}", message.urgency),
                        "short": true
                    }
                ]
            }]
        })
    }
}

impl CommunicationChannel for SlackChannel {
    fn channel_type(&self) -> &str {
        "slack"
    }

    fn capabilities(&self) -> ChannelCapabilities {
        ChannelCapabilities {
            rich_content: true,
            real_time: false,
            threading: true,
            file_attachments: false,
        }
    }

    fn status(&self) -> ChannelStatus {
        if self.webhook_url.starts_with("https://hooks.slack.com/") {
            ChannelStatus::Connected
        } else {
            ChannelStatus::Error("Invalid webhook URL format".to_string())
        }
    }

    fn send(&self, message: &ChannelMessage) -> Result<MessageId, ChannelError> {
        let payload = Self::format_payload(message);
        let url = self.webhook_url.clone();
        let client = self.client.clone();
        let msg_id = message.id.clone();

        // Since CommunicationChannel::send is sync, we need to block on the async reqwest call.
        // Use block_in_place so this is safe even when called from within an async task
        // (Handle::block_on alone would panic in that situation).
        let rt = tokio::runtime::Handle::try_current().map_err(|_| {
            ChannelError::Other("No tokio runtime available for Slack HTTP request".to_string())
        })?;

        tokio::task::block_in_place(|| {
            rt.block_on(async {
                let resp = client.post(&url).json(&payload).send().await.map_err(|e| {
                    ChannelError::DeliveryFailed(format!("Slack webhook request failed: {e}"))
                })?;

                if resp.status().is_success() {
                    Ok(msg_id)
                } else {
                    Err(ChannelError::DeliveryFailed(format!(
                        "Slack webhook returned {}: {}",
                        resp.status(),
                        resp.text().await.unwrap_or_default()
                    )))
                }
            })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_slack_message_formatting_normal() {
        let msg = ChannelMessage {
            id: MessageId::new(),
            content: "Task completed successfully".to_string(),
            urgency: Urgency::Normal,
            title: Some("Build Result".to_string()),
            category: Some("task_complete".to_string()),
            conversation: None,
        };

        let payload = SlackChannel::format_payload(&msg);

        let text = payload["text"].as_str().unwrap();
        assert!(text.contains("*Build Result*"));
        assert!(text.contains("Task completed successfully"));

        let color = payload["attachments"][0]["color"].as_str().unwrap();
        assert_eq!(color, "#28a745"); // green for Normal
    }

    #[test]
    fn test_slack_message_formatting_critical() {
        let msg = ChannelMessage {
            id: MessageId::new(),
            content: "Server is down!".to_string(),
            urgency: Urgency::Critical,
            title: None,
            category: None,
            conversation: None,
        };

        let payload = SlackChannel::format_payload(&msg);

        let text = payload["text"].as_str().unwrap();
        assert_eq!(text, "Server is down!");

        let color = payload["attachments"][0]["color"].as_str().unwrap();
        assert_eq!(color, "#dc3545"); // red for Critical
    }

    #[test]
    fn test_slack_urgency_colors() {
        let colors: Vec<(&str, Urgency)> = vec![
            ("#dc3545", Urgency::Critical),
            ("#ffc107", Urgency::High),
            ("#28a745", Urgency::Normal),
            ("#6c757d", Urgency::Low),
        ];

        for (expected_color, urgency) in colors {
            let msg = ChannelMessage {
                id: MessageId::new(),
                content: "test".to_string(),
                urgency,
                title: None,
                category: None,
                conversation: None,
            };
            let payload = SlackChannel::format_payload(&msg);
            let color = payload["attachments"][0]["color"].as_str().unwrap();
            assert_eq!(color, expected_color, "Wrong color for {urgency:?}");
        }
    }

    #[test]
    fn test_slack_from_config_valid() {
        let mut config = std::collections::HashMap::new();
        config.insert(
            "webhook_url".to_string(),
            "https://hooks.slack.com/services/T/B/xxx".to_string(),
        );

        let channel = SlackChannel::from_config(&config).unwrap();
        assert_eq!(channel.status(), ChannelStatus::Connected);
    }

    #[test]
    fn test_slack_from_config_missing_url() {
        let config = std::collections::HashMap::new();
        assert!(SlackChannel::from_config(&config).is_err());
    }

    #[test]
    fn test_slack_status_invalid_url() {
        let channel = SlackChannel::new("http://not-slack.com/webhook".to_string());
        assert!(matches!(channel.status(), ChannelStatus::Error(_)));
    }
}
