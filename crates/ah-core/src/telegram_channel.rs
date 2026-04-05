// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Telegram communication channel via Bot API.

use crate::communication::{
    ChannelCapabilities, ChannelError, ChannelMessage, ChannelStatus, CommunicationChannel,
    MessageId, Urgency,
};
use serde_json::json;

/// Telegram channel that sends messages via the Bot API.
pub struct TelegramChannel {
    bot_token: String,
    chat_id: String,
    client: reqwest::Client,
}

impl std::fmt::Debug for TelegramChannel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TelegramChannel")
            .field("chat_id", &self.chat_id)
            .field("bot_token", &"<redacted>")
            .finish()
    }
}

impl TelegramChannel {
    /// Create a new Telegram channel with the given bot token and chat ID.
    pub fn new(bot_token: String, chat_id: String) -> Self {
        Self {
            bot_token,
            chat_id,
            client: reqwest::Client::new(),
        }
    }

    /// Create from channel registry config.
    pub fn from_config(config: &std::collections::HashMap<String, String>) -> Result<Self, String> {
        let bot_token = config
            .get("bot_token")
            .ok_or("Missing 'bot_token' in Telegram channel config")?
            .clone();
        let chat_id = config
            .get("chat_id")
            .ok_or("Missing 'chat_id' in Telegram channel config")?
            .clone();
        Ok(Self::new(bot_token, chat_id))
    }

    /// Return the urgency emoji prefix for a message.
    pub fn urgency_emoji(urgency: Urgency) -> &'static str {
        match urgency {
            Urgency::Critical => "\u{1f534} ",      // 🔴
            Urgency::High => "\u{26a0}\u{fe0f} ",   // ⚠️
            Urgency::Normal => "\u{2139}\u{fe0f} ", // ℹ️
            Urgency::Low => "",
        }
    }

    /// Format a message as a Telegram sendMessage payload.
    pub fn format_payload(&self, message: &ChannelMessage) -> serde_json::Value {
        let emoji = Self::urgency_emoji(message.urgency);

        let mut text = String::new();
        if let Some(ref title) = message.title {
            text.push_str(&format!("<b>{emoji}{title}</b>\n"));
        } else if !emoji.is_empty() {
            text.push_str(emoji);
        }
        text.push_str(&message.content);

        json!({
            "chat_id": self.chat_id,
            "text": text,
            "parse_mode": "HTML"
        })
    }
}

impl CommunicationChannel for TelegramChannel {
    fn channel_type(&self) -> &str {
        "telegram"
    }

    fn capabilities(&self) -> ChannelCapabilities {
        ChannelCapabilities {
            rich_content: true,
            real_time: false,
            threading: false,
            file_attachments: false,
        }
    }

    fn status(&self) -> ChannelStatus {
        if self.bot_token.is_empty() || self.chat_id.is_empty() {
            ChannelStatus::Error("Bot token and chat_id must be non-empty".to_string())
        } else {
            ChannelStatus::Connected
        }
    }

    fn send(&self, message: &ChannelMessage) -> Result<MessageId, ChannelError> {
        let payload = self.format_payload(message);
        let url = format!("https://api.telegram.org/bot{}/sendMessage", self.bot_token);
        let client = self.client.clone();
        let msg_id = message.id.clone();

        // Since CommunicationChannel::send is sync, we need to block on the async reqwest call.
        // Use block_in_place so this is safe even when called from within an async task
        // (Handle::block_on alone would panic in that situation).
        let rt = tokio::runtime::Handle::try_current().map_err(|_| {
            ChannelError::Other("No tokio runtime available for Telegram HTTP request".to_string())
        })?;

        tokio::task::block_in_place(|| {
            rt.block_on(async {
                let resp = client.post(&url).json(&payload).send().await.map_err(|e| {
                    ChannelError::DeliveryFailed(format!("Telegram API request failed: {e}"))
                })?;

                if resp.status().is_success() {
                    Ok(msg_id)
                } else {
                    Err(ChannelError::DeliveryFailed(format!(
                        "Telegram API returned {}: {}",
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
    fn test_telegram_message_formatting_with_title() {
        let channel = TelegramChannel::new("test-token".to_string(), "12345".to_string());

        let msg = ChannelMessage {
            id: MessageId::new(),
            content: "Task completed successfully".to_string(),
            urgency: Urgency::High,
            title: Some("Build Result".to_string()),
            category: Some("task_complete".to_string()),
            conversation: None,
        };

        let payload = channel.format_payload(&msg);

        let text = payload["text"].as_str().unwrap();
        assert!(text.contains("<b>"));
        assert!(text.contains("Build Result"));
        assert!(text.contains("Task completed successfully"));
        assert_eq!(payload["chat_id"].as_str().unwrap(), "12345");
        assert_eq!(payload["parse_mode"].as_str().unwrap(), "HTML");
    }

    #[test]
    fn test_telegram_message_formatting_no_title() {
        let channel = TelegramChannel::new("test-token".to_string(), "12345".to_string());

        let msg = ChannelMessage {
            id: MessageId::new(),
            content: "Server is down!".to_string(),
            urgency: Urgency::Critical,
            title: None,
            category: None,
            conversation: None,
        };

        let payload = channel.format_payload(&msg);

        let text = payload["text"].as_str().unwrap();
        assert!(text.contains("\u{1f534}")); // 🔴
        assert!(text.contains("Server is down!"));
    }

    #[test]
    fn test_telegram_urgency_emoji_mapping() {
        assert!(TelegramChannel::urgency_emoji(Urgency::Critical).contains("\u{1f534}"));
        assert!(TelegramChannel::urgency_emoji(Urgency::High).contains("\u{26a0}"));
        assert!(TelegramChannel::urgency_emoji(Urgency::Normal).contains("\u{2139}"));
        assert_eq!(TelegramChannel::urgency_emoji(Urgency::Low), "");
    }

    #[test]
    fn test_telegram_from_config_valid() {
        let mut config = std::collections::HashMap::new();
        config.insert("bot_token".to_string(), "123:ABC".to_string());
        config.insert("chat_id".to_string(), "456".to_string());

        let channel = TelegramChannel::from_config(&config).unwrap();
        assert_eq!(channel.status(), ChannelStatus::Connected);
    }

    #[test]
    fn test_telegram_from_config_missing_token() {
        let mut config = std::collections::HashMap::new();
        config.insert("chat_id".to_string(), "456".to_string());

        let result = TelegramChannel::from_config(&config);
        assert!(result.is_err());
        assert!(result.unwrap_err().contains("bot_token"));
    }

    #[test]
    fn test_telegram_from_config_missing_chat_id() {
        let mut config = std::collections::HashMap::new();
        config.insert("bot_token".to_string(), "123:ABC".to_string());

        let result = TelegramChannel::from_config(&config);
        assert!(result.is_err());
        assert!(result.unwrap_err().contains("chat_id"));
    }

    #[test]
    fn test_telegram_status_valid_config() {
        let channel = TelegramChannel::new("123:ABC".to_string(), "456".to_string());
        assert_eq!(channel.status(), ChannelStatus::Connected);
    }

    #[test]
    fn test_telegram_status_empty_token() {
        let channel = TelegramChannel::new(String::new(), "456".to_string());
        assert!(matches!(channel.status(), ChannelStatus::Error(_)));
    }

    #[test]
    fn test_telegram_status_empty_chat_id() {
        let channel = TelegramChannel::new("123:ABC".to_string(), String::new());
        assert!(matches!(channel.status(), ChannelStatus::Error(_)));
    }
}
