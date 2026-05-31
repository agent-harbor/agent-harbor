// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Telegram communication channel via Bot API.

use crate::communication::{
    ChannelCapabilities, ChannelError, ChannelMessage, ChannelStatus, CommunicationChannel,
    ConversationContext, InboundMessage, MessageId, Urgency,
};
use serde_json::json;
use std::sync::Mutex;
use tokio::sync::mpsc;

/// Telegram channel that sends messages via the Bot API.
pub struct TelegramChannel {
    bot_token: String,
    chat_id: String,
    client: reqwest::Client,
    base_url: String,
    /// Holds the inbound receiver until `subscribe()` is called (taken once).
    inbound_rx: Mutex<Option<mpsc::Receiver<InboundMessage>>>,
    /// Handle to the background polling task, if started.
    #[allow(dead_code)]
    poll_handle: Mutex<Option<tokio::task::JoinHandle<()>>>,
}

impl std::fmt::Debug for TelegramChannel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TelegramChannel")
            .field("chat_id", &self.chat_id)
            .field("bot_token", &"<redacted>")
            .field("base_url", &self.base_url)
            .field("has_inbound_rx", &self.inbound_rx.lock().unwrap().is_some())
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
            base_url: "https://api.telegram.org".to_string(),
            inbound_rx: Mutex::new(None),
            poll_handle: Mutex::new(None),
        }
    }

    /// Override the base URL (useful for testing with a mock server).
    pub fn with_base_url(mut self, url: String) -> Self {
        self.base_url = url;
        self
    }

    /// Create from channel registry config.
    ///
    /// Honors the `AH_TELEGRAM_BASE_URL` environment variable as a base-URL
    /// override so integration tests can point the Bot API client at a mock
    /// server without recording the mock URL in `.ah/channels.toml`.  An
    /// explicit `base_url` key in the config map takes precedence over the
    /// env var.
    pub fn from_config(config: &std::collections::HashMap<String, String>) -> Result<Self, String> {
        let bot_token = config
            .get("bot_token")
            .ok_or("Missing 'bot_token' in Telegram channel config")?
            .clone();
        let chat_id = config
            .get("chat_id")
            .ok_or("Missing 'chat_id' in Telegram channel config")?
            .clone();
        let mut channel = Self::new(bot_token, chat_id);
        if let Some(base_url) = config.get("base_url") {
            channel = channel.with_base_url(base_url.clone());
        } else if let Ok(base_url) = std::env::var("AH_TELEGRAM_BASE_URL") {
            if !base_url.is_empty() {
                channel = channel.with_base_url(base_url);
            }
        }
        Ok(channel)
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

        let mut payload = json!({
            "chat_id": self.chat_id,
            "text": text,
            "parse_mode": "HTML"
        });

        // Add reply_to_message_id for threaded replies
        if let Some(ref ctx) = message.conversation {
            if let Some(ref thread_id) = ctx.thread_id {
                if let Ok(msg_id) = thread_id.parse::<i64>() {
                    payload["reply_to_message_id"] = json!(msg_id);
                }
            }
        }

        payload
    }

    /// Parse a Telegram `getUpdates` response into [`InboundMessage`]s.
    pub fn parse_updates(response_json: &serde_json::Value) -> Vec<InboundMessage> {
        let mut messages = Vec::new();
        if let Some(result) = response_json.get("result").and_then(|r| r.as_array()) {
            for update in result {
                if let Some(msg) = update.get("message") {
                    let text = msg.get("text").and_then(|t| t.as_str()).unwrap_or("").to_string();
                    let chat_id = msg
                        .get("chat")
                        .and_then(|c| c.get("id"))
                        .and_then(|i| i.as_i64())
                        .unwrap_or(0);
                    let from = msg
                        .get("from")
                        .and_then(|f| f.get("username"))
                        .and_then(|u| u.as_str())
                        .unwrap_or("unknown");
                    let message_id = msg.get("message_id").and_then(|m| m.as_i64()).unwrap_or(0);
                    let date = msg.get("date").and_then(|d| d.as_u64()).unwrap_or(0);

                    if !text.is_empty() {
                        messages.push(InboundMessage {
                            content: text,
                            sender: from.to_string(),
                            channel_type: "telegram".to_string(),
                            conversation: Some(ConversationContext {
                                conversation_id: chat_id.to_string(),
                                thread_id: Some(message_id.to_string()),
                                channel_type: "telegram".to_string(),
                                reply_to: None,
                            }),
                            timestamp: date,
                        });
                    }
                }
            }
        }
        messages
    }

    /// Start background polling for inbound messages via `getUpdates`.
    ///
    /// Returns a receiver for inbound messages and the polling task handle.
    /// The receiver is also stored internally so that [`subscribe()`] can hand
    /// it out via the [`CommunicationChannel`] trait.
    pub fn start_polling(&self) -> (mpsc::Receiver<InboundMessage>, tokio::task::JoinHandle<()>) {
        let (tx, rx) = mpsc::channel(100);
        let bot_token = self.bot_token.clone();
        let base_url = self.base_url.clone();
        let client = self.client.clone();

        let handle = tokio::spawn(async move {
            let mut offset: i64 = 0;
            loop {
                let url = format!(
                    "{}/bot{}/getUpdates?offset={}&timeout=30",
                    base_url, bot_token, offset
                );
                match client.get(&url).send().await {
                    Ok(resp) => {
                        if let Ok(json) = resp.json::<serde_json::Value>().await {
                            let messages = Self::parse_updates(&json);
                            // Update offset to acknowledge processed updates
                            if let Some(last_update) = json
                                .get("result")
                                .and_then(|r| r.as_array())
                                .and_then(|a| a.last())
                                .and_then(|u| u.get("update_id"))
                                .and_then(|id| id.as_i64())
                            {
                                offset = last_update + 1;
                            }
                            for msg in messages {
                                if tx.send(msg).await.is_err() {
                                    return; // Receiver dropped
                                }
                            }
                        }
                    }
                    Err(e) => {
                        tracing::warn!("Telegram polling error: {e}");
                        tokio::time::sleep(std::time::Duration::from_secs(5)).await;
                    }
                }
            }
        });

        (rx, handle)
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
        let url = format!("{}/bot{}/sendMessage", self.base_url, self.bot_token);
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

    fn subscribe(&self) -> Option<mpsc::Receiver<InboundMessage>> {
        self.inbound_rx.lock().unwrap().take()
    }

    /// Start long-poll `getUpdates` if it hasn't already been started.
    ///
    /// Idempotent: if [`enable_inbound`](Self::enable_inbound) has already been
    /// called (or a polling task is already running) this is a no-op so the
    /// router can safely call it from `from_registry`.
    fn enable_inbound(&self) {
        let mut handle_slot = self.poll_handle.lock().unwrap();
        if handle_slot.is_some() {
            return;
        }
        let (rx, handle) = self.start_polling();
        *self.inbound_rx.lock().unwrap() = Some(rx);
        *handle_slot = Some(handle);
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

    #[test]
    fn test_parse_updates_single_message() {
        let json: serde_json::Value = serde_json::json!({
            "ok": true,
            "result": [
                {
                    "update_id": 100,
                    "message": {
                        "message_id": 42,
                        "from": { "id": 1001, "username": "alice" },
                        "chat": { "id": 9876 },
                        "date": 1700000000,
                        "text": "Hello agent!"
                    }
                }
            ]
        });

        let msgs = TelegramChannel::parse_updates(&json);
        assert_eq!(msgs.len(), 1);

        let m = &msgs[0];
        assert_eq!(m.content, "Hello agent!");
        assert_eq!(m.sender, "alice");
        assert_eq!(m.channel_type, "telegram");
        assert_eq!(m.timestamp, 1700000000);

        let conv = m.conversation.as_ref().unwrap();
        assert_eq!(conv.conversation_id, "9876");
        assert_eq!(conv.thread_id.as_deref(), Some("42"));
        assert_eq!(conv.channel_type, "telegram");
        assert!(conv.reply_to.is_none());
    }

    #[test]
    fn test_parse_updates_multiple_messages() {
        let json: serde_json::Value = serde_json::json!({
            "ok": true,
            "result": [
                {
                    "update_id": 100,
                    "message": {
                        "message_id": 1,
                        "from": { "id": 10, "username": "bob" },
                        "chat": { "id": 111 },
                        "date": 1700000001,
                        "text": "First"
                    }
                },
                {
                    "update_id": 101,
                    "message": {
                        "message_id": 2,
                        "from": { "id": 20, "username": "carol" },
                        "chat": { "id": 222 },
                        "date": 1700000002,
                        "text": "Second"
                    }
                }
            ]
        });

        let msgs = TelegramChannel::parse_updates(&json);
        assert_eq!(msgs.len(), 2);
        assert_eq!(msgs[0].content, "First");
        assert_eq!(msgs[0].sender, "bob");
        assert_eq!(msgs[1].content, "Second");
        assert_eq!(msgs[1].sender, "carol");
    }

    #[test]
    fn test_parse_updates_empty_result() {
        let json: serde_json::Value = serde_json::json!({
            "ok": true,
            "result": []
        });

        let msgs = TelegramChannel::parse_updates(&json);
        assert!(msgs.is_empty());
    }

    #[test]
    fn test_parse_updates_missing_result() {
        let json: serde_json::Value = serde_json::json!({ "ok": false });
        let msgs = TelegramChannel::parse_updates(&json);
        assert!(msgs.is_empty());
    }

    #[test]
    fn test_parse_updates_skips_empty_text() {
        let json: serde_json::Value = serde_json::json!({
            "ok": true,
            "result": [
                {
                    "update_id": 100,
                    "message": {
                        "message_id": 1,
                        "from": { "id": 10, "username": "dave" },
                        "chat": { "id": 111 },
                        "date": 1700000000,
                        "text": ""
                    }
                }
            ]
        });

        let msgs = TelegramChannel::parse_updates(&json);
        assert!(msgs.is_empty());
    }

    #[test]
    fn test_parse_updates_skips_non_text_update() {
        // An update that has a "message" but no "text" field (e.g. a photo)
        let json: serde_json::Value = serde_json::json!({
            "ok": true,
            "result": [
                {
                    "update_id": 100,
                    "message": {
                        "message_id": 1,
                        "from": { "id": 10 },
                        "chat": { "id": 111 },
                        "date": 1700000000,
                        "photo": [{ "file_id": "abc" }]
                    }
                }
            ]
        });

        let msgs = TelegramChannel::parse_updates(&json);
        assert!(msgs.is_empty());
    }

    #[test]
    fn test_parse_updates_missing_username_defaults() {
        let json: serde_json::Value = serde_json::json!({
            "ok": true,
            "result": [
                {
                    "update_id": 100,
                    "message": {
                        "message_id": 1,
                        "from": { "id": 10 },
                        "chat": { "id": 111 },
                        "date": 1700000000,
                        "text": "no username"
                    }
                }
            ]
        });

        let msgs = TelegramChannel::parse_updates(&json);
        assert_eq!(msgs.len(), 1);
        assert_eq!(msgs[0].sender, "unknown");
    }

    #[test]
    fn test_telegram_reply_to_message_id_propagation() {
        let channel = TelegramChannel::new("test-token".to_string(), "12345".to_string());

        let msg = ChannelMessage {
            id: MessageId::new(),
            content: "Threaded reply".to_string(),
            urgency: Urgency::Normal,
            title: None,
            category: None,
            conversation: Some(ConversationContext {
                conversation_id: "12345".to_string(),
                thread_id: Some("42".to_string()),
                channel_type: "telegram".to_string(),
                reply_to: None,
            }),
        };

        let payload = channel.format_payload(&msg);
        assert_eq!(payload["reply_to_message_id"].as_i64().unwrap(), 42);
    }

    #[test]
    fn test_telegram_no_reply_without_context() {
        let channel = TelegramChannel::new("test-token".to_string(), "12345".to_string());

        let msg = ChannelMessage {
            id: MessageId::new(),
            content: "No reply".to_string(),
            urgency: Urgency::Normal,
            title: None,
            category: None,
            conversation: None,
        };

        let payload = channel.format_payload(&msg);
        assert!(payload.get("reply_to_message_id").is_none());
    }

    #[test]
    fn test_telegram_no_reply_with_non_numeric_thread_id() {
        let channel = TelegramChannel::new("test-token".to_string(), "12345".to_string());

        let msg = ChannelMessage {
            id: MessageId::new(),
            content: "Bad thread id".to_string(),
            urgency: Urgency::Normal,
            title: None,
            category: None,
            conversation: Some(ConversationContext {
                conversation_id: "12345".to_string(),
                thread_id: Some("not-a-number".to_string()),
                channel_type: "telegram".to_string(),
                reply_to: None,
            }),
        };

        let payload = channel.format_payload(&msg);
        assert!(payload.get("reply_to_message_id").is_none());
    }
}

#[cfg(test)]
mod e2e_tests {
    use super::*;
    use wiremock::{Mock, MockServer, ResponseTemplate};

    #[tokio::test(flavor = "multi_thread")]
    async fn test_telegram_send_e2e_wiremock() {
        let server = MockServer::start().await;

        Mock::given(wiremock::matchers::method("POST"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({"ok": true, "result": {}})),
            )
            .mount(&server)
            .await;

        let channel = TelegramChannel::new("test-token".to_string(), "12345".to_string())
            .with_base_url(server.uri());

        let msg = ChannelMessage {
            id: MessageId::new(),
            content: "Hello from test".to_string(),
            urgency: Urgency::Normal,
            title: None,
            category: None,
            conversation: None,
        };

        let result = channel.send(&msg);
        assert!(result.is_ok());

        let requests = server.received_requests().await.unwrap();
        assert_eq!(requests.len(), 1);

        // Verify URL path contains the bot token
        assert!(requests[0].url.path().contains("test-token"));

        let body: serde_json::Value = serde_json::from_slice(&requests[0].body).unwrap();
        assert_eq!(body["chat_id"].as_str().unwrap(), "12345");
        assert!(body["text"].as_str().unwrap().contains("Hello from test"));
        assert_eq!(body["parse_mode"].as_str().unwrap(), "HTML");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn test_telegram_send_with_reply_e2e() {
        let server = MockServer::start().await;

        Mock::given(wiremock::matchers::method("POST"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({"ok": true, "result": {}})),
            )
            .mount(&server)
            .await;

        let channel = TelegramChannel::new("test-token".to_string(), "12345".to_string())
            .with_base_url(server.uri());

        let msg = ChannelMessage {
            id: MessageId::new(),
            content: "Reply".to_string(),
            urgency: Urgency::Normal,
            title: None,
            category: None,
            conversation: Some(ConversationContext {
                conversation_id: "12345".to_string(),
                thread_id: Some("42".to_string()),
                channel_type: "telegram".to_string(),
                reply_to: None,
            }),
        };

        channel.send(&msg).unwrap();

        let requests = server.received_requests().await.unwrap();
        let body: serde_json::Value = serde_json::from_slice(&requests[0].body).unwrap();
        assert_eq!(body["reply_to_message_id"].as_i64().unwrap(), 42);
    }

    #[tokio::test]
    async fn test_telegram_get_updates_e2e() {
        let server = MockServer::start().await;

        let updates_response = serde_json::json!({
            "ok": true,
            "result": [{
                "update_id": 123,
                "message": {
                    "message_id": 456,
                    "date": 1700000000,
                    "chat": {"id": 789},
                    "from": {"username": "testuser"},
                    "text": "Hello bot"
                }
            }]
        });

        Mock::given(wiremock::matchers::method("GET"))
            .respond_with(ResponseTemplate::new(200).set_body_json(updates_response))
            .mount(&server)
            .await;

        // Test parse_updates with a real HTTP response
        let client = reqwest::Client::new();
        let resp = client
            .get(format!("{}/bottest-token/getUpdates", server.uri()))
            .send()
            .await
            .unwrap();
        let json: serde_json::Value = resp.json().await.unwrap();

        let messages = TelegramChannel::parse_updates(&json);
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0].content, "Hello bot");
        assert_eq!(messages[0].sender, "testuser");
    }
}
