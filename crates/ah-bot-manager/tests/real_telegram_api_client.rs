// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! L1 test for [`ah_bot_manager::RealTelegramApiClient`].
//!
//! Spins up a wiremock server, points the client at it, and exercises
//! `send_message` + `get_updates` over the real HTTP wire format.  This
//! is the M2 verification cell that proves the reqwest-based client
//! produces and consumes Bot API payloads compatible with the canonical
//! Telegram API.  The dispatcher-level test that uses the mock client
//! lives in `ah-rest-server/tests` (`shared_bot_end_to_end_onboarding_mock`).

use ah_bot_manager::{RealTelegramApiClient, SendMessage, TelegramApiClient};
use wiremock::matchers::{method, path_regex};
use wiremock::{Mock, MockServer, ResponseTemplate};

/// `real_telegram_api_client_against_wiremock` — `send_message` /
/// `get_updates` round-trip through wiremock — proves wire format
/// compatibility.
#[tokio::test(flavor = "multi_thread")]
async fn real_telegram_api_client_against_wiremock() {
    let server = MockServer::start().await;

    // Telegram returns one Update on the first long-poll.
    Mock::given(method("GET"))
        .and(path_regex(r"^/bot.*/getUpdates$"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "ok": true,
            "result": [
                {
                    "update_id": 1001,
                    "message": {
                        "message_id": 42,
                        "from": { "id": 555, "username": "alice" },
                        "chat": { "id": -100, "type": "private" },
                        "date": 1700000000,
                        "text": "hello agent harbor"
                    }
                }
            ]
        })))
        .mount(&server)
        .await;

    Mock::given(method("POST"))
        .and(path_regex(r"^/bot.*/sendMessage$"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "ok": true,
            "result": {
                "message_id": 99,
                "chat": { "id": -100 },
                "date": 1700000001,
                "text": "ack"
            }
        })))
        .mount(&server)
        .await;

    let client = RealTelegramApiClient::new("test-token").with_base_url(server.uri());

    let updates = client.get_updates(0, 0).await.expect("get_updates");
    assert_eq!(updates.len(), 1, "wiremock surfaced exactly one update");
    let upd = &updates[0];
    assert_eq!(upd.update_id, 1001);
    let msg = upd.message.as_ref().expect("update has message");
    assert_eq!(msg.message_id, 42);
    assert_eq!(msg.chat.id, -100);
    assert_eq!(msg.text.as_deref(), Some("hello agent harbor"));

    // Send a message and assert the body wiremock received matches what
    // Telegram would expect.
    let payload = SendMessage {
        chat_id: "-100".to_string(),
        text: "ack".to_string(),
        parse_mode: Some("HTML".to_string()),
        reply_to_message_id: Some(42),
    };
    let msg_id = client.send_message(&payload).await.expect("send_message");
    assert_eq!(msg_id, 99, "send_message returns the Telegram message_id");

    let received = server.received_requests().await.unwrap_or_default();
    let send_req = received
        .iter()
        .find(|r| r.url.path().ends_with("/sendMessage"))
        .expect("wiremock recorded sendMessage POST");

    let body: serde_json::Value = serde_json::from_slice(&send_req.body).expect("body is JSON");
    assert_eq!(body["chat_id"].as_str().unwrap_or_default(), "-100");
    assert_eq!(body["text"].as_str().unwrap_or_default(), "ack");
    assert_eq!(body["parse_mode"].as_str().unwrap_or_default(), "HTML");
    assert_eq!(body["reply_to_message_id"].as_i64(), Some(42));

    // URL path embeds the bot token.
    assert!(
        send_req.url.path().contains("test-token"),
        "Bot API URL must embed the token, got {}",
        send_req.url.path()
    );
}
