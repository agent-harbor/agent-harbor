// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Channel test harness: mock Slack/Telegram servers + message routing.

use ah_bot_manager::RealTelegramApiClient;
use ah_core::communication::{
    ChannelError, ChannelMessage, ChannelRouter, ConversationContext, InboundMessage, MessageId,
};
use ah_core::slack_channel::SlackChannel;
use ah_core::telegram_channel::TelegramChannel;
use ah_scenario_format::{ChannelInboundData, ChannelOutboundAssertion};
use std::sync::Arc;
use wiremock::{Mock, MockServer, ResponseTemplate};

/// Build a [`TelegramChannel`] backed by a [`RealTelegramApiClient`] whose
/// base URL points at a wiremock server.  Replaces the legacy
/// `TelegramChannel::new(...).with_base_url(...)` builder that lived on
/// `TelegramChannel` before the M2 connector-abstraction refactor.
fn telegram_channel_for_wiremock(base_url: String) -> TelegramChannel {
    let api =
        Arc::new(RealTelegramApiClient::new("test-bot-token".to_string()).with_base_url(base_url));
    TelegramChannel::from_api(api, "12345".to_string())
}

/// Manages mock channel servers and captures outbound messages.
pub struct ChannelTestHarness {
    pub slack_server: MockServer,
    pub telegram_server: MockServer,
    pub router: ChannelRouter,
}

impl ChannelTestHarness {
    /// Start mock servers and create channels pointing at them.
    pub async fn start() -> Self {
        let slack_server = MockServer::start().await;
        let telegram_server = MockServer::start().await;

        // Mount mock responses
        Mock::given(wiremock::matchers::method("POST"))
            .respond_with(ResponseTemplate::new(200).set_body_string("ok"))
            .mount(&slack_server)
            .await;

        Mock::given(wiremock::matchers::method("POST"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({"ok": true, "result": {}})),
            )
            .mount(&telegram_server)
            .await;

        // Create channels pointing at mock servers
        let slack = SlackChannel::new(slack_server.uri());
        let telegram = telegram_channel_for_wiremock(telegram_server.uri());

        let router = ChannelRouter::new(vec![Box::new(slack), Box::new(telegram)]);

        Self {
            slack_server,
            telegram_server,
            router,
        }
    }

    /// Inject an inbound message into the channel router (simulating user input).
    pub fn inject_inbound(&self, data: &ChannelInboundData) -> InboundMessage {
        InboundMessage {
            content: data.content.clone(),
            sender: data.sender.clone().unwrap_or_else(|| "test-user".to_string()),
            platform_user_id: data.sender.clone(),
            channel_type: data.channel.clone(),
            conversation: Some(ConversationContext {
                conversation_id: data.channel.clone(),
                thread_id: data.thread_id.clone(),
                channel_type: data.channel.clone(),
                reply_to: None,
                chat_kind: None,
            }),
            timestamp: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs(),
            mentions: Vec::new(),
            reply_to: None,
        }
    }

    /// Send a message through the router (agent -> user direction).
    pub fn send_outbound(&self, message: &ChannelMessage) -> Result<MessageId, ChannelError> {
        self.router.route(message)
    }

    /// Get all outbound messages captured by the Slack mock server.
    pub async fn slack_outbound(&self) -> Vec<serde_json::Value> {
        self.slack_server
            .received_requests()
            .await
            .unwrap_or_default()
            .into_iter()
            .filter_map(|r| serde_json::from_slice(&r.body).ok())
            .collect()
    }

    /// Get all outbound messages captured by the Telegram mock server.
    pub async fn telegram_outbound(&self) -> Vec<serde_json::Value> {
        self.telegram_server
            .received_requests()
            .await
            .unwrap_or_default()
            .into_iter()
            .filter_map(|r| serde_json::from_slice(&r.body).ok())
            .collect()
    }

    /// Create a new `ChannelRouter` pointing at the same mock servers.
    ///
    /// Useful for constructing a `StatusReporter` that routes through
    /// the same wiremock instances used by this harness.
    pub fn router_clone(&self) -> ChannelRouter {
        let slack = SlackChannel::new(self.slack_server.uri());
        let telegram = telegram_channel_for_wiremock(self.telegram_server.uri());
        ChannelRouter::new(vec![Box::new(slack), Box::new(telegram)])
    }

    /// Create a `ChannelRouter` containing only the named channel,
    /// backed by the same mock server used by this harness.
    pub fn router_for_channel(&self, channel: &str) -> ChannelRouter {
        match channel {
            "slack" => {
                let slack = SlackChannel::new(self.slack_server.uri());
                ChannelRouter::new(vec![Box::new(slack)])
            }
            "telegram" => {
                let telegram = telegram_channel_for_wiremock(self.telegram_server.uri());
                ChannelRouter::new(vec![Box::new(telegram)])
            }
            other => panic!("Unknown channel for router_for_channel: {other}"),
        }
    }

    /// Assert that an expected outbound message was delivered.
    pub async fn assert_channel_outbound(&self, expected: &ChannelOutboundAssertion) {
        let messages = match expected.channel.as_str() {
            "slack" => self.slack_outbound().await,
            "telegram" => self.telegram_outbound().await,
            other => panic!("Unknown channel: {other}"),
        };

        assert!(
            !messages.is_empty(),
            "Expected outbound message on channel '{}' but none were sent",
            expected.channel
        );

        // If content_contains is specified, check the last message
        if let Some(ref expected_content) = expected.content_contains {
            let last_msg = messages.last().unwrap();
            let text = match expected.channel.as_str() {
                "slack" => last_msg["text"].as_str().unwrap_or(""),
                "telegram" => last_msg["text"].as_str().unwrap_or(""),
                _ => "",
            };
            assert!(
                text.contains(expected_content),
                "Expected channel '{}' message to contain '{}', but got: {}",
                expected.channel,
                expected_content,
                text
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_core::communication::Urgency;

    #[tokio::test(flavor = "multi_thread")]
    async fn test_channel_harness_start_and_send() {
        let harness = ChannelTestHarness::start().await;

        // Send a message through the router
        let msg = ChannelMessage {
            id: MessageId::new(),
            content: "Task started".to_string(),
            urgency: Urgency::Normal,
            title: Some("Status Update".to_string()),
            category: Some("task_progress".to_string()),
            conversation: None,
        };

        let result = harness.send_outbound(&msg);
        assert!(result.is_ok(), "Send should succeed: {result:?}");

        // Verify Slack received the message (first connected channel)
        let slack_msgs = harness.slack_outbound().await;
        assert!(!slack_msgs.is_empty(), "Slack should receive the message");
        assert!(slack_msgs[0]["text"].as_str().unwrap().contains("Task started"));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn test_channel_harness_inject_inbound() {
        let harness = ChannelTestHarness::start().await;

        let data = ChannelInboundData {
            channel: "slack".to_string(),
            content: "Implement hello.py".to_string(),
            sender: Some("U12345".to_string()),
            thread_id: Some("1700000001.000100".to_string()),
        };

        let inbound = harness.inject_inbound(&data);
        assert_eq!(inbound.content, "Implement hello.py");
        assert_eq!(inbound.sender, "U12345");
        assert_eq!(inbound.channel_type, "slack");
        assert!(inbound.conversation.is_some());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn test_channel_harness_assert_outbound() {
        let harness = ChannelTestHarness::start().await;

        // Send a message
        let msg = ChannelMessage {
            id: MessageId::new(),
            content: "Build completed successfully".to_string(),
            urgency: Urgency::Normal,
            title: None,
            category: Some("task_completed".to_string()),
            conversation: None,
        };
        harness.send_outbound(&msg).unwrap();

        // Assert it was delivered
        let assertion = ChannelOutboundAssertion {
            channel: "slack".to_string(),
            category: Some("task_completed".to_string()),
            content_contains: Some("completed".to_string()),
        };
        harness.assert_channel_outbound(&assertion).await;
    }
}
