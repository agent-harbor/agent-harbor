// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Wire-format roundtrip test for [`ah_bot_manager::RealSlackApiClient`].
//!
//! Spins up a wiremock server, points the client at it, and exercises
//! `chat.postMessage` over the real HTTP wire format.  This is the M1
//! verification cell that proves the reqwest-based Slack client
//! produces payloads compatible with the canonical Slack Web API.  The
//! dispatcher-level test that uses the mock client + AH REST server
//! lives next door in `slack_m1.rs`.

use ah_bot_manager::conversational_channel::OrgInstall;
use ah_bot_manager::{
    RealSlackApiClient, SlackApiClient, adapters::slack::client::SLACK_CHANNEL_TYPE,
};
use std::collections::HashMap;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const BOT_TOKEN: &str = "xoxb-test-token";

/// `slack_post_message_roundtrip` — wiremock stubs
/// `https://slack.com/api/chat.postMessage`; `RealSlackApiClient` sends
/// a message; assert the recorded request body has the expected
/// `channel`, `blocks`, and `Authorization` header.
#[tokio::test(flavor = "multi_thread")]
async fn slack_post_message_roundtrip() {
    let server = MockServer::start().await;

    Mock::given(method("POST"))
        .and(path("/chat.postMessage"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "ok": true,
            "channel": "C12345",
            "ts": "1700000001.000200",
            "message": {
                "ts": "1700000001.000200",
                "text": "ack",
            }
        })))
        .mount(&server)
        .await;

    let client = RealSlackApiClient::new().with_base_url(server.uri());

    let mut extra = HashMap::new();
    extra.insert(
        "access_token".to_string(),
        serde_json::Value::String(BOT_TOKEN.to_string()),
    );
    extra.insert(
        "team_id".to_string(),
        serde_json::Value::String("T1".to_string()),
    );
    let install = OrgInstall {
        id: "1".to_string(),
        channel_type: SLACK_CHANNEL_TYPE.to_string(),
        bot_handle: "agent-harbor".to_string(),
        tenant_id: "default".to_string(),
        extra,
    };

    let blocks = vec![serde_json::json!({
        "type": "section",
        "text": { "type": "mrkdwn", "text": "ack" }
    })];

    let ts = client
        .post_message(&install, "C12345", &blocks, Some("ack"), None)
        .await
        .expect("post_message");
    assert_eq!(
        ts, "1700000001.000200",
        "chat.postMessage returns the new ts"
    );

    // Inspect the request wiremock received.
    let received = server.received_requests().await.unwrap_or_default();
    let req = received
        .iter()
        .find(|r| r.url.path().ends_with("/chat.postMessage"))
        .expect("wiremock recorded chat.postMessage POST");

    let body: serde_json::Value = serde_json::from_slice(&req.body).expect("body is JSON");
    assert_eq!(
        body["channel"].as_str().unwrap_or_default(),
        "C12345",
        "channel field carries through"
    );
    assert_eq!(
        body["text"].as_str().unwrap_or_default(),
        "ack",
        "text fallback travels alongside blocks"
    );
    let body_blocks = body["blocks"].as_array().expect("blocks is an array");
    assert_eq!(body_blocks.len(), 1, "exactly one block sent");
    assert_eq!(
        body_blocks[0]["type"].as_str().unwrap_or_default(),
        "section",
        "first block's type"
    );

    // Authorization header must carry `Bearer xoxb-...`.
    let auth = req
        .headers
        .get(reqwest::header::AUTHORIZATION)
        .map(|v| v.to_str().unwrap_or_default().to_string())
        .unwrap_or_default();
    assert_eq!(
        auth,
        format!("Bearer {BOT_TOKEN}"),
        "Authorization header carries the bot token as a Bearer"
    );
}
