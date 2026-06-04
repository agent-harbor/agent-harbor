// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Slack-Chat M1 integration tests.
//!
//! These tests boot the AH REST server in-process against an in-memory
//! SQLite DB seeded with a `chat_org_installs` row, then exercise the
//! Slack webhook endpoint end-to-end:
//!
//! - `slack_m1_url_verification_handshake` — Slack's setup-time
//!   `url_verification` envelope is echoed back within Slack's 3-second
//!   SLA.  The body is signed with the install's signing secret so the
//!   handler's HMAC verification accepts it.
//! - `slack_m1_inbound_to_outbound` — a `message.im` event is posted to
//!   the webhook with a valid signature; a `ScriptedSlackDispatcher`
//!   responds; the recorded outbound `chat.postMessage` lands on the
//!   per-row `MockSlackApiClient`.

use ah_bot_manager::adapters::slack::signature::{
    SLACK_SIGNATURE_HEADER, SLACK_TIMESTAMP_HEADER, compute_signature,
};
use ah_bot_manager::{
    ChannelStore, ChatOrgInstallStore, CreateChannelParams, CreateOrgInstallParams,
    MockSlackApiClient,
};
use ah_local_db::{DEFAULT_TENANT_ID, TenantContext};
use ah_rest_server::Server;
use ah_rest_server::config::ServerConfig;
use ah_rest_server::dependencies::DefaultServerDependencies;
use ah_rest_server::slack_inbound::{ScriptedSlackDispatcher, SingleSlackClientResolver};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

const SIGNING_SECRET: &str = "test-slack-signing-secret";
const WEBHOOK_SECRET: &str = "wh-secret-slack-m1";
const TEAM_ID: &str = "T123";
const BOT_USER_ID: &str = "U_BOT";
const HUMAN_USER_ID: &str = "U_HUMAN";
const IM_CHANNEL_ID: &str = "D_IM";

/// Seed a `channels` row + matching Slack `chat_org_installs` row.
/// The install metadata carries the per-install routing secret
/// (`webhook_secret`) the dispatcher looks up by, plus the per-install
/// signing secret used for HMAC verification.
async fn seed_slack_install(channel_store: &dyn ChannelStore, install_store: &ChatOrgInstallStore) {
    let tenant = TenantContext::default();
    let channel = channel_store
        .create(
            &tenant,
            &CreateChannelParams {
                channel_type: "slack".to_string(),
                chat_id: None,
                token: Some(String::from_utf8_lossy(b"xoxb-test-token").into_owned()),
                agent: None,
                workspace_path: None,
                model: None,
                config: HashMap::new(),
                purpose: None,
                transport: None,
                production: false,
                id: None,
            },
        )
        .await
        .expect("create channels row");

    install_store
        .create(CreateOrgInstallParams {
            channel_id: channel.record.id.clone(),
            channel_type: "slack".to_string(),
            platform_org_id: TEAM_ID.to_string(),
            platform_base_url: None,
            access_token_enc: b"xoxb-test-token".to_vec(),
            tenant_id: DEFAULT_TENANT_ID.to_string(),
            installed_by_ah_user_id: "installer".to_string(),
            install_metadata: Some(serde_json::json!({
                "webhook_secret": WEBHOOK_SECRET,
                "signing_secret": SIGNING_SECRET,
                "bot_user_id": BOT_USER_ID,
            })),
            enterprise_id: None,
        })
        .await
        .expect("create chat_org_installs row");
}

/// Sign `body` for the test's well-known `SIGNING_SECRET` using the
/// current Unix timestamp.  Returns the `(timestamp, signature)` pair
/// the test sets on the `X-Slack-Request-Timestamp` /
/// `X-Slack-Signature` headers.
fn sign_for_test(body: &[u8]) -> (String, String) {
    let now = chrono::Utc::now().timestamp();
    let ts = now.to_string();
    let sig = compute_signature(SIGNING_SECRET.as_bytes(), &ts, body);
    (ts, sig)
}

/// `slack_m1_url_verification_handshake` — POST `url_verification`
/// envelope to `/api/v1/chat/slack/webhook/{secret}`; response within
/// 3 s: 200 + body echoing the `challenge` value (per Slack's setup
/// SLA).
#[tokio::test(flavor = "multi_thread")]
async fn slack_m1_url_verification_handshake() {
    let _ = tracing_subscriber::fmt::try_init();

    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        database_path: ":memory:".to_string(),
        ..ServerConfig::default()
    };
    let state = DefaultServerDependencies::new(config.clone()).await.expect("deps").into_state();
    seed_slack_install(
        state.channel_store.as_ref(),
        state.chat_org_installs.as_ref(),
    )
    .await;

    let server = Server::with_state(config, state).await.expect("server");
    let bound = server.bind().await.expect("bind");
    let addr = bound.local_addr();
    let serve = tokio::spawn(async move {
        let _ = bound.serve().await;
    });

    let challenge = "3eZbrw1aBm2rZgRNFdxV2595E9CY3gmdALWMmHkvFXO7tYXAYM8P";
    let body = serde_json::json!({
        "type": "url_verification",
        "token": "ignored-legacy-token",
        "challenge": challenge,
    });
    let body_bytes = serde_json::to_vec(&body).expect("serialize body");
    let (ts, sig) = sign_for_test(&body_bytes);

    let url = format!("http://{addr}/api/v1/chat/slack/webhook/{WEBHOOK_SECRET}");
    let client = reqwest::Client::new();

    let start = std::time::Instant::now();
    let resp = tokio::time::timeout(
        Duration::from_secs(3),
        client
            .post(&url)
            .header(SLACK_SIGNATURE_HEADER, &sig)
            .header(SLACK_TIMESTAMP_HEADER, &ts)
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .body(body_bytes)
            .send(),
    )
    .await
    .expect("url_verification must respond within 3s (Slack SLA)")
    .expect("post");
    let elapsed = start.elapsed();
    assert!(
        elapsed < Duration::from_secs(3),
        "url_verification took {elapsed:?}; Slack requires <3s"
    );

    assert_eq!(resp.status().as_u16(), 200, "url_verification returns 200");
    let resp_body: serde_json::Value = resp.json().await.expect("response is JSON");
    assert_eq!(
        resp_body.get("challenge").and_then(|v| v.as_str()),
        Some(challenge),
        "response echoes the challenge value verbatim"
    );

    serve.abort();
}

/// `slack_m1_inbound_to_outbound` — a `message.im` event posted to the
/// webhook with a valid signature lands on the dispatcher; the
/// dispatcher replies via the per-row `MockSlackApiClient`; the test
/// asserts the recorded outbound `chat.postMessage` call has the
/// expected channel + Block-Kit body.
#[tokio::test(flavor = "multi_thread")]
async fn slack_m1_inbound_to_outbound() {
    let _ = tracing_subscriber::fmt::try_init();

    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        database_path: ":memory:".to_string(),
        ..ServerConfig::default()
    };
    let mut state =
        DefaultServerDependencies::new(config.clone()).await.expect("deps").into_state();

    // Seed the install row.
    seed_slack_install(
        state.channel_store.as_ref(),
        state.chat_org_installs.as_ref(),
    )
    .await;

    // Inject the scripted dispatcher + a single-row mock-resolver.
    let mock_client = Arc::new(MockSlackApiClient::new());
    let dispatcher = ScriptedSlackDispatcher::new("M1 agent reply");
    state.slack_dispatcher = Some(dispatcher.clone());
    state.slack_api_per_row = Some(Arc::new(SingleSlackClientResolver {
        client: mock_client.clone(),
    }));

    let server = Server::with_state(config, state).await.expect("server");
    let bound = server.bind().await.expect("bind");
    let addr = bound.local_addr();
    let serve = tokio::spawn(async move {
        let _ = bound.serve().await;
    });

    // Build a `message.im` event envelope and sign it.
    let envelope = serde_json::json!({
        "type": "event_callback",
        "team_id": TEAM_ID,
        "event": {
            "type": "message",
            "channel": IM_CHANNEL_ID,
            "channel_type": "im",
            "user": HUMAN_USER_ID,
            "ts": "1700000000.000100",
            "text": "/ask hello agent harbor",
        },
        "authorizations": [
            { "team_id": TEAM_ID, "user_id": BOT_USER_ID, "is_bot": true }
        ],
        "event_id": "Ev0001",
        "event_time": 1700000000,
    });
    let body_bytes = serde_json::to_vec(&envelope).expect("serialize event envelope");
    let (ts, sig) = sign_for_test(&body_bytes);

    let url = format!("http://{addr}/api/v1/chat/slack/webhook/{WEBHOOK_SECRET}");
    let client = reqwest::Client::new();
    let resp = client
        .post(&url)
        .header(SLACK_SIGNATURE_HEADER, &sig)
        .header(SLACK_TIMESTAMP_HEADER, &ts)
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .body(body_bytes)
        .send()
        .await
        .expect("post");
    assert_eq!(
        resp.status().as_u16(),
        200,
        "event_callback returns 200 on successful dispatch"
    );

    // Poll for the dispatcher to record the inbound and the mock
    // client to receive the outbound `chat.postMessage`.
    let deadline = std::time::Instant::now() + Duration::from_secs(8);
    while std::time::Instant::now() < deadline {
        if !dispatcher.seen().is_empty() && !mock_client.outbox().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(40)).await;
    }

    let seen = dispatcher.seen();
    assert_eq!(
        seen.len(),
        1,
        "dispatcher observed exactly one inbound event"
    );
    let (install, parsed) = &seen[0];
    assert_eq!(install.channel_type, "slack");
    assert_eq!(install.platform_org_id, TEAM_ID);
    assert_eq!(parsed.channel, IM_CHANNEL_ID);
    assert_eq!(parsed.user, HUMAN_USER_ID);
    assert_eq!(parsed.text, "/ask hello agent harbor");

    let outbox = mock_client.outbox();
    assert_eq!(
        outbox.len(),
        1,
        "mock client received exactly one chat.postMessage"
    );
    let call = &outbox[0];
    assert_eq!(call.channel, IM_CHANNEL_ID);
    assert!(!call.blocks.is_empty(), "outbound carries Block Kit blocks");
    assert_eq!(
        call.text.as_deref(),
        Some("M1 agent reply"),
        "outbound carries the scripted reply as the text fallback"
    );

    serve.abort();
}

/// `slack_m1_webhook_invalid_signature_returns_401` — a `message.im`
/// event with a tampered signature is rejected with 401 and never
/// reaches the dispatcher.  Slice-1 sanity test (not in the spec's
/// verification list but defends a critical security boundary).
#[tokio::test(flavor = "multi_thread")]
async fn slack_m1_webhook_invalid_signature_returns_401() {
    let _ = tracing_subscriber::fmt::try_init();

    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        database_path: ":memory:".to_string(),
        ..ServerConfig::default()
    };
    let mut state =
        DefaultServerDependencies::new(config.clone()).await.expect("deps").into_state();
    seed_slack_install(
        state.channel_store.as_ref(),
        state.chat_org_installs.as_ref(),
    )
    .await;

    let mock_client = Arc::new(MockSlackApiClient::new());
    let dispatcher = ScriptedSlackDispatcher::new("should not fire");
    state.slack_dispatcher = Some(dispatcher.clone());
    state.slack_api_per_row = Some(Arc::new(SingleSlackClientResolver {
        client: mock_client.clone(),
    }));

    let server = Server::with_state(config, state).await.expect("server");
    let bound = server.bind().await.expect("bind");
    let addr = bound.local_addr();
    let serve = tokio::spawn(async move {
        let _ = bound.serve().await;
    });

    let envelope = serde_json::json!({
        "type": "event_callback",
        "team_id": TEAM_ID,
        "event": {
            "type": "message",
            "channel": IM_CHANNEL_ID,
            "user": HUMAN_USER_ID,
            "ts": "1700000000.000100",
            "text": "/ask hello",
        }
    });
    let body_bytes = serde_json::to_vec(&envelope).expect("serialize");
    let now = chrono::Utc::now().timestamp().to_string();
    // Forge a signature with the wrong secret.
    let bad_sig = compute_signature(b"wrong-signing-secret", &now, &body_bytes);

    let url = format!("http://{addr}/api/v1/chat/slack/webhook/{WEBHOOK_SECRET}");
    let resp = reqwest::Client::new()
        .post(&url)
        .header(SLACK_SIGNATURE_HEADER, &bad_sig)
        .header(SLACK_TIMESTAMP_HEADER, &now)
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .body(body_bytes)
        .send()
        .await
        .expect("post");
    assert_eq!(
        resp.status().as_u16(),
        401,
        "tampered signature must be rejected"
    );
    assert!(
        dispatcher.seen().is_empty(),
        "dispatcher must not be invoked when signature fails"
    );

    serve.abort();
}
