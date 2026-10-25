// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Slack communication channel via Incoming Webhooks.

use crate::communication::{
    ChannelCapabilities, ChannelError, ChannelMessage, ChannelStatus, CommunicationChannel,
    ConversationContext, InboundMessage, MessageId, Urgency,
};
use serde_json::json;
use std::sync::Mutex;
use tokio::sync::mpsc;

/// Slack channel that sends messages via Incoming Webhooks.
pub struct SlackChannel {
    webhook_url: String,
    client: reqwest::Client,
    /// Holds the inbound receiver until `subscribe()` is called (taken once).
    inbound_rx: Mutex<Option<mpsc::Receiver<InboundMessage>>>,
}

impl SlackChannel {
    /// Create a new Slack channel with the given webhook URL.
    pub fn new(webhook_url: String) -> Self {
        Self {
            webhook_url,
            client: reqwest::Client::new(),
            inbound_rx: Mutex::new(None),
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

        let mut payload = json!({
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
        });

        // Add thread_ts for threaded replies
        if let Some(ref ctx) = message.conversation {
            if let Some(ref thread_id) = ctx.thread_id {
                payload["thread_ts"] = serde_json::Value::String(thread_id.clone());
            }
        }

        payload
    }

    /// Parse a Slack Events API payload into an [`InboundMessage`].
    ///
    /// Expects the standard Events API envelope:
    /// ```json
    /// { "event": { "type": "message", "text": "...", "user": "U...", ... } }
    /// ```
    ///
    /// Returns `None` for non-message events, bot messages, and sub-typed
    /// messages (edits, joins, etc.) to avoid echo loops.
    pub fn parse_event(event_json: &serde_json::Value) -> Option<InboundMessage> {
        let event = event_json.get("event")?;
        let event_type = event.get("type")?.as_str()?;

        if event_type != "message" {
            return None;
        }

        // Skip bot messages and sub-typed events (edits, joins, etc.)
        if event.get("bot_id").is_some() || event.get("subtype").is_some() {
            return None;
        }

        let text = event.get("text")?.as_str()?.to_string();
        let user = event.get("user").and_then(|u| u.as_str()).unwrap_or("unknown").to_string();
        let channel = event.get("channel").and_then(|c| c.as_str()).unwrap_or("").to_string();
        let ts = event.get("ts").and_then(|t| t.as_str()).unwrap_or("0");
        let thread_ts = event.get("thread_ts").and_then(|t| t.as_str()).map(String::from);

        let timestamp = ts.split('.').next().and_then(|s| s.parse::<u64>().ok()).unwrap_or(0);

        Some(InboundMessage {
            content: text,
            sender: user.clone(),
            platform_user_id: Some(user),
            channel_type: "slack".to_string(),
            conversation: Some(ConversationContext {
                conversation_id: channel,
                thread_id: thread_ts.or_else(|| Some(ts.to_string())),
                channel_type: "slack".to_string(),
                reply_to: None,
                chat_kind: None,
            }),
            timestamp,
            mentions: Vec::new(),
            reply_to: None,
        })
    }

    /// Store an externally-created receiver so that [`subscribe()`] can hand
    /// it out.  This is useful when inbound messages are produced by an
    /// external event source (e.g. a Socket Mode WebSocket task or an HTTP
    /// handler for the Events API).
    pub fn set_inbound_receiver(&self, rx: mpsc::Receiver<InboundMessage>) {
        *self.inbound_rx.lock().unwrap() = Some(rx);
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
            // An incoming webhook posts text: no drawing surface, no hosted
            // HTML, and no route that turns a reply into a feedback answer.
            annotation: false,
            interactive_html: false,
            variant_comparison: false,
            inline_reply: false,
        }
    }

    fn status(&self) -> ChannelStatus {
        if self.webhook_url.starts_with("http://") || self.webhook_url.starts_with("https://") {
            ChannelStatus::Connected
        } else {
            ChannelStatus::Error(
                "Invalid webhook URL: must start with http:// or https://".to_string(),
            )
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
                // A transport failure, a 5xx and a 429 (rate limited) may
                // succeed later; any other refusal repeats. See
                // <https://api.slack.com/messaging/webhooks#handling_errors>
                // and <https://api.slack.com/apis/rate-limits>.
                let resp = client.post(&url).json(&payload).send().await.map_err(|e| {
                    ChannelError::Unavailable(format!("Slack webhook request failed: {e}"))
                })?;

                let status = resp.status();
                if status.is_success() {
                    Ok(msg_id)
                } else {
                    let message = format!(
                        "Slack webhook returned {}: {}",
                        status,
                        resp.text().await.unwrap_or_default()
                    );
                    if status.is_server_error() || status == reqwest::StatusCode::TOO_MANY_REQUESTS
                    {
                        Err(ChannelError::Unavailable(message))
                    } else {
                        Err(ChannelError::DeliveryFailed(message))
                    }
                }
            })
        })
    }

    fn subscribe(&self) -> Option<mpsc::Receiver<InboundMessage>> {
        self.inbound_rx.lock().unwrap().take()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
    fn test_slack_from_config_missing_url() {
        let config = std::collections::HashMap::new();
        assert!(SlackChannel::from_config(&config).is_err());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_slack_status_invalid_url() {
        let channel = SlackChannel::new("ftp://invalid-protocol/webhook".to_string());
        assert!(matches!(channel.status(), ChannelStatus::Error(_)));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_event_normal_message() {
        let json: serde_json::Value = serde_json::json!({
            "event": {
                "type": "message",
                "text": "Hey agent, status?",
                "user": "U12345",
                "channel": "C99999",
                "ts": "1700000000.000100"
            }
        });

        let msg = SlackChannel::parse_event(&json).unwrap();
        assert_eq!(msg.content, "Hey agent, status?");
        assert_eq!(msg.sender, "U12345");
        assert_eq!(msg.channel_type, "slack");
        assert_eq!(msg.timestamp, 1700000000);

        let conv = msg.conversation.as_ref().unwrap();
        assert_eq!(conv.conversation_id, "C99999");
        // No thread_ts, so thread_id falls back to ts
        assert_eq!(conv.thread_id.as_deref(), Some("1700000000.000100"));
        assert_eq!(conv.channel_type, "slack");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_event_threaded_reply() {
        let json: serde_json::Value = serde_json::json!({
            "event": {
                "type": "message",
                "text": "Replying in thread",
                "user": "U55555",
                "channel": "C11111",
                "ts": "1700000002.000200",
                "thread_ts": "1700000001.000100"
            }
        });

        let msg = SlackChannel::parse_event(&json).unwrap();
        assert_eq!(msg.content, "Replying in thread");

        let conv = msg.conversation.as_ref().unwrap();
        assert_eq!(conv.thread_id.as_deref(), Some("1700000001.000100"));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_event_skips_bot_message() {
        let json: serde_json::Value = serde_json::json!({
            "event": {
                "type": "message",
                "text": "I am a bot",
                "bot_id": "B12345",
                "channel": "C99999",
                "ts": "1700000000.000100"
            }
        });

        assert!(SlackChannel::parse_event(&json).is_none());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_event_skips_subtype() {
        let json: serde_json::Value = serde_json::json!({
            "event": {
                "type": "message",
                "subtype": "message_changed",
                "text": "edited",
                "user": "U12345",
                "channel": "C99999",
                "ts": "1700000000.000100"
            }
        });

        assert!(SlackChannel::parse_event(&json).is_none());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_event_skips_non_message_event() {
        let json: serde_json::Value = serde_json::json!({
            "event": {
                "type": "reaction_added",
                "user": "U12345",
                "reaction": "thumbsup"
            }
        });

        assert!(SlackChannel::parse_event(&json).is_none());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_event_missing_event_field() {
        let json: serde_json::Value = serde_json::json!({ "challenge": "abc" });
        assert!(SlackChannel::parse_event(&json).is_none());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_event_missing_text() {
        let json: serde_json::Value = serde_json::json!({
            "event": {
                "type": "message",
                "user": "U12345",
                "channel": "C99999",
                "ts": "1700000000.000100"
            }
        });

        assert!(SlackChannel::parse_event(&json).is_none());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_event_missing_user_defaults() {
        let json: serde_json::Value = serde_json::json!({
            "event": {
                "type": "message",
                "text": "anonymous msg",
                "channel": "C99999",
                "ts": "1700000000.000100"
            }
        });

        let msg = SlackChannel::parse_event(&json).unwrap();
        assert_eq!(msg.sender, "unknown");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_slack_thread_propagation() {
        let msg = ChannelMessage {
            id: MessageId::new(),
            content: "Threaded reply".to_string(),
            urgency: Urgency::Normal,
            title: None,
            category: None,
            conversation: Some(ConversationContext {
                conversation_id: "C12345".to_string(),
                thread_id: Some("1700000001.000100".to_string()),
                channel_type: "slack".to_string(),
                reply_to: None,
                chat_kind: None,
            }),
        };

        let payload = SlackChannel::format_payload(&msg);
        assert_eq!(payload["thread_ts"].as_str().unwrap(), "1700000001.000100");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_slack_no_thread_ts_without_context() {
        let msg = ChannelMessage {
            id: MessageId::new(),
            content: "No thread".to_string(),
            urgency: Urgency::Normal,
            title: None,
            category: None,
            conversation: None,
        };

        let payload = SlackChannel::format_payload(&msg);
        assert!(payload.get("thread_ts").is_none());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_slack_no_thread_ts_without_thread_id() {
        let msg = ChannelMessage {
            id: MessageId::new(),
            content: "No thread id".to_string(),
            urgency: Urgency::Normal,
            title: None,
            category: None,
            conversation: Some(ConversationContext {
                conversation_id: "C12345".to_string(),
                thread_id: None,
                channel_type: "slack".to_string(),
                reply_to: None,
                chat_kind: None,
            }),
        };

        let payload = SlackChannel::format_payload(&msg);
        assert!(payload.get("thread_ts").is_none());
    }
}

#[cfg(test)]
mod e2e_tests {
    use super::*;
    use wiremock::{Mock, MockServer, ResponseTemplate};

    #[tokio::test(flavor = "multi_thread")]
    #[serial_test::parallel(env)]
    async fn test_slack_send_e2e_wiremock() {
        let server = MockServer::start().await;

        Mock::given(wiremock::matchers::method("POST"))
            .respond_with(ResponseTemplate::new(200).set_body_string("ok"))
            .mount(&server)
            .await;

        let channel = SlackChannel::new(server.uri());
        let msg = ChannelMessage {
            id: MessageId::new(),
            content: "Build succeeded!".to_string(),
            urgency: Urgency::Normal,
            title: Some("CI Result".to_string()),
            category: None,
            conversation: None,
        };

        let result = channel.send(&msg);
        assert!(result.is_ok(), "send() should succeed: {result:?}");

        let requests = server.received_requests().await.unwrap();
        assert_eq!(
            requests.len(),
            1,
            "Should have received exactly one request"
        );

        let body: serde_json::Value = serde_json::from_slice(&requests[0].body).unwrap();
        assert!(body["text"].as_str().unwrap().contains("Build succeeded!"));
        assert!(body["text"].as_str().unwrap().contains("*CI Result*"));
        assert_eq!(body["attachments"][0]["color"].as_str().unwrap(), "#28a745");
    }

    #[tokio::test(flavor = "multi_thread")]
    #[serial_test::parallel(env)]
    async fn test_slack_send_thread_e2e() {
        let server = MockServer::start().await;

        Mock::given(wiremock::matchers::method("POST"))
            .respond_with(ResponseTemplate::new(200).set_body_string("ok"))
            .mount(&server)
            .await;

        let channel = SlackChannel::new(server.uri());
        let msg = ChannelMessage {
            id: MessageId::new(),
            content: "Reply in thread".to_string(),
            urgency: Urgency::Normal,
            title: None,
            category: None,
            conversation: Some(ConversationContext {
                conversation_id: "C1234".to_string(),
                thread_id: Some("1700000001.000100".to_string()),
                channel_type: "slack".to_string(),
                reply_to: None,
                chat_kind: None,
            }),
        };

        channel.send(&msg).unwrap();

        let requests = server.received_requests().await.unwrap();
        let body: serde_json::Value = serde_json::from_slice(&requests[0].body).unwrap();
        assert_eq!(body["thread_ts"].as_str().unwrap(), "1700000001.000100");
    }

    #[tokio::test(flavor = "multi_thread")]
    #[serial_test::parallel(env)]
    async fn test_slack_send_error_on_server_failure() {
        let server = MockServer::start().await;

        Mock::given(wiremock::matchers::method("POST"))
            .respond_with(ResponseTemplate::new(500).set_body_string("internal error"))
            .mount(&server)
            .await;

        let channel = SlackChannel::new(server.uri());
        let msg = ChannelMessage {
            id: MessageId::new(),
            content: "test".to_string(),
            urgency: Urgency::Normal,
            title: None,
            category: None,
            conversation: None,
        };

        let result = channel.send(&msg);
        assert!(result.is_err(), "Should fail on 500 response");
    }
}
