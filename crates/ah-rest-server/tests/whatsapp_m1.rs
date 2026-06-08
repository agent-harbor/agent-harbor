// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! WhatsApp-Channel M1 integration tests.
//!
//! These tests boot the AH REST server in-process against an in-memory
//! SQLite DB seeded with a `chat_org_installs` row for WhatsApp +
//! wiremock representing the WhatsApp Cloud API (`graph.facebook.com`),
//! then exercise the WhatsApp webhook endpoint end-to-end:
//!
//! - `whatsapp_m1_inbound_to_outbound` — POST a signed text message
//!   webhook → signature verify → `wamid` dedup → session-window
//!   bump → scripted dispatcher → outbound `send_text_message` lands
//!   on wiremock with the right body.
//! - `whatsapp_m1_verification_handshake` — GET with `hub.mode=subscribe`
//!   echoes the challenge when the `verify_token` matches, 403s on
//!   mismatch.
//! - `whatsapp_m1_idempotency_wamid_dedup` — POST the same `wamid`
//!   twice; only one dispatch + only one Cloud API call.

use ah_bot_manager::adapters::whatsapp::signature::{WHATSAPP_SIGNATURE_HEADER, compute_signature};
use ah_bot_manager::{
    ChannelStore, ChatOrgInstallStore, CreateChannelParams, CreateOrgInstallParams,
    RealWhatsAppApiClient,
};
use ah_local_db::{DEFAULT_TENANT_ID, TenantContext};
use ah_rest_server::Server;
use ah_rest_server::config::ServerConfig;
use ah_rest_server::dependencies::DefaultServerDependencies;
use ah_rest_server::whatsapp_inbound::{ScriptedWhatsAppDispatcher, SingleWhatsAppClientResolver};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;
use wiremock::matchers::{header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const APP_SECRET: &str = "test-whatsapp-app-secret";
const WEBHOOK_SECRET: &str = "wh-secret-whatsapp-m1";
const VERIFY_TOKEN: &str = "test-verify-token-9001";
const PHONE_NUMBER_ID: &str = "PNI_BOT_1";
const BUSINESS_ACCOUNT_ID: &str = "100200300400500";
const ACCESS_TOKEN: &str = "EAAlongLivedAccessToken";
const SENDER_PHONE: &str = "14155551234";
const REPLY_BODY: &str = "Acknowledged — scripted WhatsApp M1 reply.";

/// Seed a `channels` row + matching WhatsApp `chat_org_installs` row.
/// The install metadata carries the per-install URL-routing secret
/// (`webhook_secret`), the App Secret (`app_secret`) used for
/// `X-Hub-Signature-256` verification, the Meta-issued
/// `verify_token` used by the registration handshake, and the
/// `phone_number_id` the API client uses to construct outbound URLs.
async fn seed_whatsapp_install(
    channel_store: &dyn ChannelStore,
    install_store: &ChatOrgInstallStore,
) {
    let tenant = TenantContext::default();
    let channel = channel_store
        .create(
            &tenant,
            &CreateChannelParams {
                channel_type: "whatsapp".to_string(),
                chat_id: None,
                token: Some(String::from_utf8_lossy(ACCESS_TOKEN.as_bytes()).into_owned()),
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
            channel_type: "whatsapp".to_string(),
            platform_org_id: BUSINESS_ACCOUNT_ID.to_string(),
            platform_base_url: None,
            access_token_enc: ACCESS_TOKEN.as_bytes().to_vec(),
            tenant_id: DEFAULT_TENANT_ID.to_string(),
            installed_by_ah_user_id: "installer".to_string(),
            install_metadata: Some(serde_json::json!({
                "webhook_secret": WEBHOOK_SECRET,
                "app_secret": APP_SECRET,
                "verify_token": VERIFY_TOKEN,
                "phone_number_id": PHONE_NUMBER_ID,
                "business_account_id": BUSINESS_ACCOUNT_ID,
                "display_phone_number": "+15551234567",
            })),
            enterprise_id: None,
        })
        .await
        .expect("create chat_org_installs row");
}

fn sign_for_test(body: &[u8]) -> String {
    compute_signature(APP_SECRET.as_bytes(), body)
}

fn text_message_envelope(wamid: &str, body: &str) -> serde_json::Value {
    serde_json::json!({
        "object": "whatsapp_business_account",
        "entry": [{
            "id": BUSINESS_ACCOUNT_ID,
            "changes": [{
                "value": {
                    "messaging_product": "whatsapp",
                    "metadata": {
                        "phone_number_id": PHONE_NUMBER_ID,
                        "display_phone_number": "+15551234567",
                    },
                    "contacts": [{
                        "profile": {"name": "Alice"},
                        "wa_id": SENDER_PHONE
                    }],
                    "messages": [{
                        "from": SENDER_PHONE,
                        "id": wamid,
                        "timestamp": "1700000000",
                        "type": "text",
                        "text": {"body": body}
                    }]
                },
                "field": "messages"
            }]
        }]
    })
}

#[tokio::test(flavor = "multi_thread")]
async fn whatsapp_m1_inbound_to_outbound() {
    let _ = tracing_subscriber::fmt::try_init();

    // Spin up wiremock to stand in for graph.facebook.com.  Stub the
    // outbound `POST /<phone_number_id>/messages` endpoint that the
    // scripted dispatcher hits when it sends the reply.
    let cloud_api = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path(format!("/{PHONE_NUMBER_ID}/messages")))
        .and(header(
            "authorization",
            format!("Bearer {ACCESS_TOKEN}").as_str(),
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "messaging_product": "whatsapp",
            "contacts": [{"input": SENDER_PHONE, "wa_id": SENDER_PHONE}],
            "messages": [{"id": "wamid.OUTBOUND_001"}],
        })))
        .expect(1)
        .mount(&cloud_api)
        .await;

    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        database_path: ":memory:".to_string(),
        ..ServerConfig::default()
    };
    let mut state =
        DefaultServerDependencies::new(config.clone()).await.expect("deps").into_state();

    seed_whatsapp_install(
        state.channel_store.as_ref(),
        state.chat_org_installs.as_ref(),
    )
    .await;

    let api_client = Arc::new(RealWhatsAppApiClient::new().with_base_url(cloud_api.uri()));
    let dispatcher = ScriptedWhatsAppDispatcher::new(REPLY_BODY);
    state.whatsapp_dispatcher = Some(dispatcher.clone());
    state.whatsapp_api_per_row = Some(Arc::new(SingleWhatsAppClientResolver {
        client: api_client.clone(),
    }));

    let server = Server::with_state(config, state.clone()).await.expect("server");
    let bound = server.bind().await.expect("bind");
    let addr = bound.local_addr();
    let serve = tokio::spawn(async move {
        let _ = bound.serve().await;
    });

    let wamid = "wamid.INBOUND_M1_001";
    let body = serde_json::to_vec(&text_message_envelope(wamid, "hello agent"))
        .expect("serialize webhook payload");
    let sig = sign_for_test(&body);

    let url = format!("http://{addr}/api/v1/chat/whatsapp/webhook/{WEBHOOK_SECRET}");
    let client = reqwest::Client::new();
    let resp = client
        .post(&url)
        .header(WHATSAPP_SIGNATURE_HEADER, &sig)
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .body(body)
        .send()
        .await
        .expect("post webhook");
    assert_eq!(
        resp.status().as_u16(),
        200,
        "fresh webhook delivery returns 200"
    );

    // Poll for the dispatcher + wiremock to record.
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while std::time::Instant::now() < deadline {
        let recorded = cloud_api.received_requests().await.unwrap_or_default();
        if !dispatcher.seen().is_empty() && !recorded.is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(40)).await;
    }

    let seen = dispatcher.seen();
    assert_eq!(
        seen.len(),
        1,
        "dispatcher observed exactly one inbound message"
    );
    let (install, parsed) = &seen[0];
    assert_eq!(install.channel_type, "whatsapp");
    assert_eq!(parsed.business_account_id, BUSINESS_ACCOUNT_ID);
    assert_eq!(parsed.phone_number_id, PHONE_NUMBER_ID);
    assert_eq!(parsed.sender_phone, SENDER_PHONE);
    assert_eq!(parsed.wamid, wamid);
    assert_eq!(parsed.text.as_deref(), Some("hello agent"));

    // Assert wiremock recorded the outbound POST with the right body.
    let recorded = cloud_api.received_requests().await.expect("recorded requests");
    assert_eq!(
        recorded.len(),
        1,
        "cloud API observed exactly one outbound messages POST"
    );
    let outbound = &recorded[0];
    let outbound_json: serde_json::Value =
        serde_json::from_slice(&outbound.body).expect("outbound body is JSON");
    assert_eq!(
        outbound_json["messaging_product"].as_str(),
        Some("whatsapp")
    );
    assert_eq!(outbound_json["to"].as_str(), Some(SENDER_PHONE));
    assert_eq!(outbound_json["type"].as_str(), Some("text"));
    assert_eq!(outbound_json["text"]["body"].as_str(), Some(REPLY_BODY));

    // The session-window tracker bumped the per-recipient timestamp.
    assert_eq!(
        state.whatsapp_session_tracker.last_inbound(SENDER_PHONE),
        Some(1_700_000_000),
        "tracker recorded the inbound timestamp"
    );

    // The dedup row landed in the deliveries table.
    assert!(
        state.chat_webhook_deliveries.exists(wamid).await.expect("exists check"),
        "wamid recorded in chat_webhook_deliveries"
    );

    serve.abort();
}

#[tokio::test(flavor = "multi_thread")]
async fn whatsapp_m1_verification_handshake() {
    let _ = tracing_subscriber::fmt::try_init();

    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        database_path: ":memory:".to_string(),
        ..ServerConfig::default()
    };
    let state = DefaultServerDependencies::new(config.clone()).await.expect("deps").into_state();
    seed_whatsapp_install(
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

    let challenge = "test123";
    let url = format!("http://{addr}/api/v1/chat/whatsapp/webhook/{WEBHOOK_SECRET}");
    let client = reqwest::Client::new();

    // Matching verify_token → 200 + body == challenge.
    let resp = client
        .get(&url)
        .query(&[
            ("hub.mode", "subscribe"),
            ("hub.challenge", challenge),
            ("hub.verify_token", VERIFY_TOKEN),
        ])
        .send()
        .await
        .expect("verification GET");
    assert_eq!(
        resp.status().as_u16(),
        200,
        "matching verify_token returns 200"
    );
    let body_text = resp.text().await.expect("body");
    assert_eq!(body_text, challenge, "body echoes the bare challenge value");

    // Mismatched verify_token → 403.
    let resp = client
        .get(&url)
        .query(&[
            ("hub.mode", "subscribe"),
            ("hub.challenge", challenge),
            ("hub.verify_token", "WRONG_TOKEN"),
        ])
        .send()
        .await
        .expect("verification GET (wrong token)");
    assert_eq!(
        resp.status().as_u16(),
        403,
        "mismatched verify_token returns 403"
    );

    // Wrong mode → 403 too (Meta's hub.mode must be "subscribe").
    let resp = client
        .get(&url)
        .query(&[
            ("hub.mode", "unsubscribe"),
            ("hub.challenge", challenge),
            ("hub.verify_token", VERIFY_TOKEN),
        ])
        .send()
        .await
        .expect("verification GET (wrong mode)");
    assert_eq!(
        resp.status().as_u16(),
        403,
        "non-subscribe mode returns 403"
    );

    serve.abort();
}

#[tokio::test(flavor = "multi_thread")]
async fn whatsapp_m1_idempotency_wamid_dedup() {
    let _ = tracing_subscriber::fmt::try_init();

    let cloud_api = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path(format!("/{PHONE_NUMBER_ID}/messages")))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "messaging_product": "whatsapp",
            "contacts": [{"input": SENDER_PHONE, "wa_id": SENDER_PHONE}],
            "messages": [{"id": "wamid.OUTBOUND_002"}],
        })))
        // Crucially: expect exactly one outbound POST, regardless of how
        // many inbound deliveries Meta retries.
        .expect(1)
        .mount(&cloud_api)
        .await;

    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        database_path: ":memory:".to_string(),
        ..ServerConfig::default()
    };
    let mut state =
        DefaultServerDependencies::new(config.clone()).await.expect("deps").into_state();

    seed_whatsapp_install(
        state.channel_store.as_ref(),
        state.chat_org_installs.as_ref(),
    )
    .await;

    let api_client = Arc::new(RealWhatsAppApiClient::new().with_base_url(cloud_api.uri()));
    let dispatcher = ScriptedWhatsAppDispatcher::new(REPLY_BODY);
    state.whatsapp_dispatcher = Some(dispatcher.clone());
    state.whatsapp_api_per_row = Some(Arc::new(SingleWhatsAppClientResolver {
        client: api_client.clone(),
    }));

    let server = Server::with_state(config, state.clone()).await.expect("server");
    let bound = server.bind().await.expect("bind");
    let addr = bound.local_addr();
    let serve = tokio::spawn(async move {
        let _ = bound.serve().await;
    });

    let wamid = "wamid.IDEMPOTENT_001";
    let body =
        serde_json::to_vec(&text_message_envelope(wamid, "duplicate test")).expect("serialize");
    let sig = sign_for_test(&body);
    let url = format!("http://{addr}/api/v1/chat/whatsapp/webhook/{WEBHOOK_SECRET}");
    let client = reqwest::Client::new();

    // First delivery — dispatches.
    let resp1 = client
        .post(&url)
        .header(WHATSAPP_SIGNATURE_HEADER, &sig)
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .body(body.clone())
        .send()
        .await
        .expect("post 1");
    assert_eq!(resp1.status().as_u16(), 200);

    // Wait for the first dispatch.
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while std::time::Instant::now() < deadline {
        if !dispatcher.seen().is_empty()
            && !cloud_api.received_requests().await.unwrap_or_default().is_empty()
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(40)).await;
    }
    assert_eq!(dispatcher.seen().len(), 1);

    // Second delivery — same wamid — must NOT dispatch.
    let resp2 = client
        .post(&url)
        .header(WHATSAPP_SIGNATURE_HEADER, &sig)
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .body(body)
        .send()
        .await
        .expect("post 2");
    assert_eq!(
        resp2.status().as_u16(),
        200,
        "duplicate delivery still 200-OKs"
    );

    // Give the runtime a moment to potentially mis-fire a duplicate
    // dispatch.  The `.expect(1)` mount above would flag a second
    // outbound POST during drop, but we also assert here for clarity.
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(
        dispatcher.seen().len(),
        1,
        "duplicate wamid did NOT trigger a second dispatch"
    );
    let recorded = cloud_api.received_requests().await.unwrap_or_default();
    assert_eq!(
        recorded.len(),
        1,
        "duplicate wamid did NOT trigger a second outbound POST (got {})",
        recorded.len()
    );

    serve.abort();
}
