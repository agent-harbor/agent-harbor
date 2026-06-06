// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! WhatsApp-Channel M2 integration tests.
//!
//! Five verification entries from `specs/Public/WhatsApp-Channel.milestones.org`:
//!
//! 1. `whatsapp_install_validates_access_token` — POST
//!    `/chat/whatsapp/install` calls Cloud API's
//!    `GET /<phone_number_id>`; valid creds → 200 + row inserted;
//!    invalid creds (wiremock 401) → 400 + no row.
//! 2. `whatsapp_user_bind_via_text_token` — POST
//!    `/chat/start-tokens` mints a `/bind`-token + `wa.me` deep link;
//!    a webhook delivery with body `/bind <token>` inserts a
//!    `chat_user_bindings` row + sends a confirmation reply.
//! 3. `whatsapp_user_bind_rejects_replayed_token` — replaying the
//!    same `/bind <token>` does NOT insert a second row and does NOT
//!    send a second reply.
//! 4. `whatsapp_unbound_sender_gets_hint` — unbound senders receive
//!    the hint reply when `install_metadata.send_unbound_hint=true`,
//!    silent drop otherwise.
//! 5. `whatsapp_session_window_falls_back_to_template` — when the
//!    24h window has expired, the dispatcher falls back to a
//!    pre-approved template message instead of free-form text.

use ah_bot_manager::adapters::whatsapp::signature::{
    WHATSAPP_SIGNATURE_HEADER, compute_signature,
};
use ah_bot_manager::{
    CHAT_USER_BIND_SCOPE, ChannelStore, ChatOrgInstallStore, CreateChannelParams,
    CreateOrgInstallParams, RealWhatsAppApiClient, StartTokenClaims,
};
use ah_local_db::{DEFAULT_TENANT_ID, TenantContext};
use ah_rest_server::Server;
use ah_rest_server::config::ServerConfig;
use ah_rest_server::dependencies::DefaultServerDependencies;
use ah_rest_server::whatsapp_inbound::{
    ProductionWhatsAppDispatcher, ScriptedWhatsAppDispatcher, SingleWhatsAppClientResolver,
};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};

static DB_COUNTER: AtomicU64 = AtomicU64::new(0);

fn fresh_db_path() -> String {
    let pid = std::process::id();
    let n = DB_COUNTER.fetch_add(1, Ordering::SeqCst);
    let p = std::env::temp_dir().join(format!("ah_whatsapp_m2_{pid}_{n}.sqlite"));
    let _ = std::fs::remove_file(&p);
    format!("sqlite:{}", p.display())
}
use std::sync::Arc;
use std::time::Duration;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const APP_SECRET: &str = "test-whatsapp-app-secret-m2";
const WEBHOOK_SECRET: &str = "wh-secret-whatsapp-m2";
const VERIFY_TOKEN: &str = "test-verify-token-m2";
const PHONE_NUMBER_ID: &str = "PNI_BOT_M2";
const BUSINESS_ACCOUNT_ID: &str = "200300400500";
const ACCESS_TOKEN: &str = "EAA_M2_AccessToken";
const SENDER_PHONE: &str = "14155551234";
const REPLY_BODY: &str = "Acknowledged — scripted WhatsApp M2 agent reply.";
const DISPLAY_PHONE: &str = "+15551234567";

// ---------------------------------------------------------------------------
// Shared fixtures
// ---------------------------------------------------------------------------

/// Seed a `channels` row + matching WhatsApp `chat_org_installs` row.
/// Mirrors the M1 seeder but with M2-specific install metadata
/// (`send_unbound_hint`, `agent_reply_template`).
async fn seed_whatsapp_install(
    channel_store: &dyn ChannelStore,
    install_store: &ChatOrgInstallStore,
    send_unbound_hint: bool,
    agent_reply_template: Option<&str>,
) {
    let tenant = TenantContext::default();
    let channel = channel_store
        .create(
            &tenant,
            &CreateChannelParams {
                channel_type: "whatsapp".to_string(),
                chat_id: None,
                token: Some(ACCESS_TOKEN.to_string()),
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

    let mut metadata = serde_json::json!({
        "webhook_secret": WEBHOOK_SECRET,
        "app_secret": APP_SECRET,
        "verify_token": VERIFY_TOKEN,
        "phone_number_id": PHONE_NUMBER_ID,
        "business_account_id": BUSINESS_ACCOUNT_ID,
        "display_phone_number": DISPLAY_PHONE,
        "send_unbound_hint": send_unbound_hint,
    });
    if let Some(tpl) = agent_reply_template {
        metadata
            .as_object_mut()
            .unwrap()
            .insert("agent_reply_template".to_string(), serde_json::Value::String(tpl.to_string()));
        metadata
            .as_object_mut()
            .unwrap()
            .insert("agent_reply_template_language".to_string(), serde_json::Value::String("en_US".to_string()));
    }

    install_store
        .create(CreateOrgInstallParams {
            channel_id: channel.record.id.clone(),
            channel_type: "whatsapp".to_string(),
            platform_org_id: PHONE_NUMBER_ID.to_string(),
            platform_base_url: None,
            access_token_enc: ACCESS_TOKEN.as_bytes().to_vec(),
            tenant_id: DEFAULT_TENANT_ID.to_string(),
            installed_by_ah_user_id: "installer".to_string(),
            install_metadata: Some(metadata),
            enterprise_id: None,
        })
        .await
        .expect("create chat_org_installs row");
}

fn sign_for_test(body: &[u8]) -> String {
    compute_signature(APP_SECRET.as_bytes(), body)
}

fn text_message_envelope(wamid: &str, body: &str, sender: &str, ts: i64) -> serde_json::Value {
    serde_json::json!({
        "object": "whatsapp_business_account",
        "entry": [{
            "id": BUSINESS_ACCOUNT_ID,
            "changes": [{
                "value": {
                    "messaging_product": "whatsapp",
                    "metadata": {
                        "phone_number_id": PHONE_NUMBER_ID,
                        "display_phone_number": DISPLAY_PHONE,
                    },
                    "contacts": [{
                        "profile": {"name": "Alice"},
                        "wa_id": sender
                    }],
                    "messages": [{
                        "from": sender,
                        "id": wamid,
                        "timestamp": ts.to_string(),
                        "type": "text",
                        "text": {"body": body}
                    }]
                },
                "field": "messages"
            }]
        }]
    })
}

async fn wait_until<F, Fut>(dur: Duration, mut cond: F) -> bool
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    let deadline = std::time::Instant::now() + dur;
    while std::time::Instant::now() < deadline {
        if cond().await {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(40)).await;
    }
    false
}

// ---------------------------------------------------------------------------
// 1. whatsapp_install_validates_access_token
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn whatsapp_install_validates_access_token() {
    let _ = tracing_subscriber::fmt::try_init();

    // wiremock stand-in for graph.facebook.com.
    let cloud_api = MockServer::start().await;

    // Happy path: GET /<phone_number_id> returns the business profile.
    Mock::given(method("GET"))
        .and(path(format!("/{PHONE_NUMBER_ID}")))
        .and(wiremock::matchers::header(
            "authorization",
            format!("Bearer {ACCESS_TOKEN}").as_str(),
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "id": PHONE_NUMBER_ID,
            "display_phone_number": DISPLAY_PHONE,
            "verified_name": "Acme Co.",
        })))
        .mount(&cloud_api)
        .await;

    // Bad creds: any other Bearer header returns 401.
    Mock::given(method("GET"))
        .and(path(format!("/{PHONE_NUMBER_ID}")))
        .respond_with(ResponseTemplate::new(401).set_body_json(serde_json::json!({
            "error": {"message": "Invalid OAuth access token", "code": 190}
        })))
        .mount(&cloud_api)
        .await;

    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        database_path: fresh_db_path(),
        public_base_url: Some("https://ah.example.com".to_string()),
        ..ServerConfig::default()
    };
    let mut state =
        DefaultServerDependencies::new(config.clone()).await.expect("deps").into_state();

    // Point the install handler's validation client at wiremock by
    // installing a per-row resolver that always returns a wiremock-
    // targeting RealWhatsAppApiClient.
    let api_client =
        Arc::new(RealWhatsAppApiClient::new().with_base_url(cloud_api.uri()));
    state.whatsapp_api_per_row = Some(Arc::new(SingleWhatsAppClientResolver {
        client: api_client.clone(),
    }));

    let server = Server::with_state(config, state.clone()).await.expect("server");
    let bound = server.bind().await.expect("bind");
    let addr = bound.local_addr();
    let serve = tokio::spawn(async move {
        let _ = bound.serve().await;
    });

    let http = reqwest::Client::new();
    let url = format!("http://{addr}/api/v1/chat/whatsapp/install");

    // Happy path: valid access_token → 200 + row inserted.
    let body = serde_json::json!({
        "tenant_id": DEFAULT_TENANT_ID,
        "phone_number_id": PHONE_NUMBER_ID,
        "business_account_id": BUSINESS_ACCOUNT_ID,
        "access_token": ACCESS_TOKEN,
        "app_secret": APP_SECRET,
        "verify_token": VERIFY_TOKEN,
        "send_unbound_hint": false,
    });
    let resp = http.post(&url).json(&body).send().await.expect("install POST");
    let status = resp.status();
    let resp_body: serde_json::Value = resp.json().await.expect("install json");
    assert_eq!(
        status,
        reqwest::StatusCode::OK,
        "valid creds returns 200; body={resp_body}"
    );
    assert!(
        resp_body.get("install_id").and_then(|v| v.as_i64()).is_some(),
        "install_id present in response"
    );
    let webhook_url = resp_body
        .get("webhook_url")
        .and_then(|v| v.as_str())
        .expect("webhook_url present")
        .to_string();
    assert!(
        webhook_url.starts_with("https://ah.example.com/api/v1/chat/whatsapp/webhook/"),
        "webhook URL is composed against public_base_url; got {webhook_url}"
    );

    let rows = state
        .chat_org_installs
        .list_active_for_tenant("whatsapp", DEFAULT_TENANT_ID)
        .await
        .expect("list installs");
    assert_eq!(rows.len(), 1, "exactly one install row inserted");
    let row = &rows[0];
    assert_eq!(row.platform_org_id, PHONE_NUMBER_ID);
    let metadata = row.metadata_json();
    assert_eq!(
        metadata.get("display_phone_number").and_then(|v| v.as_str()),
        Some(DISPLAY_PHONE),
        "validation populated display_phone_number from Cloud API response"
    );
    // Encrypted material must NOT contain the plaintext access token.
    let enc_b64 = metadata
        .get("access_token_enc_ciphertext")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    assert!(
        !enc_b64.is_empty() && !enc_b64.contains(ACCESS_TOKEN),
        "encrypted access_token must not contain plaintext"
    );
    let app_enc_b64 = metadata
        .get("app_secret_enc_ciphertext")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    assert!(
        !app_enc_b64.is_empty() && !app_enc_b64.contains(APP_SECRET),
        "encrypted app_secret must not contain plaintext"
    );

    // Bad creds path: wiremock returns 401 for a bad token.  We
    // achieve this by pointing the per-row resolver at a
    // different mock server set up to reject any bearer.
    let bad_api = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path(format!("/{PHONE_NUMBER_ID}")))
        .respond_with(ResponseTemplate::new(401).set_body_json(serde_json::json!({
            "error": {"message": "Invalid OAuth access token", "code": 190}
        })))
        .mount(&bad_api)
        .await;
    // Swap the resolver before issuing the bad-creds request.
    let mut state2 = state.clone();
    let bad_client =
        Arc::new(RealWhatsAppApiClient::new().with_base_url(bad_api.uri()));
    state2.whatsapp_api_per_row = Some(Arc::new(SingleWhatsAppClientResolver {
        client: bad_client.clone(),
    }));
    // Boot a second server using the bad resolver state.
    let bad_config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        database_path: fresh_db_path(),
        ..ServerConfig::default()
    };
    let bad_server = Server::with_state(bad_config.clone(), state2.clone()).await.expect("bad server");
    let bad_bound = bad_server.bind().await.expect("bad bind");
    let bad_addr = bad_bound.local_addr();
    let bad_serve = tokio::spawn(async move {
        let _ = bad_bound.serve().await;
    });

    let bad_body = serde_json::json!({
        "tenant_id": DEFAULT_TENANT_ID,
        "phone_number_id": PHONE_NUMBER_ID,
        "business_account_id": BUSINESS_ACCOUNT_ID,
        "access_token": "WRONG_TOKEN",
        "app_secret": APP_SECRET,
        "verify_token": VERIFY_TOKEN,
    });
    let resp = http
        .post(format!("http://{bad_addr}/api/v1/chat/whatsapp/install"))
        .json(&bad_body)
        .send()
        .await
        .expect("bad install POST");
    let bad_status = resp.status();
    let bad_text = resp.text().await.unwrap_or_default();
    assert!(
        bad_status.is_client_error(),
        "bad token → 4xx; got {bad_status} body={bad_text}"
    );
    assert!(
        bad_text.to_ascii_lowercase().contains("access token")
            || bad_text.to_ascii_lowercase().contains("rejected")
            || bad_text.to_ascii_lowercase().contains("401")
            || bad_text.to_ascii_lowercase().contains("cloud api"),
        "diagnostic must point at the access-token failure; got {bad_text}"
    );

    let rows_after_bad = state2
        .chat_org_installs
        .list_active_for_tenant("whatsapp", DEFAULT_TENANT_ID)
        .await
        .expect("list");
    // state2 was cloned BEFORE the bad-cred POST, but `state2.chat_org_installs`
    // shares the same SQLite pool as `state`.  After the bad call, the
    // count should still equal the single happy-path row.
    assert_eq!(
        rows_after_bad.len(),
        1,
        "bad credentials must not insert a row"
    );

    serve.abort();
    bad_serve.abort();
}

// ---------------------------------------------------------------------------
// 2. whatsapp_user_bind_via_text_token
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn whatsapp_user_bind_via_text_token() {
    let _ = tracing_subscriber::fmt::try_init();

    let cloud_api = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path(format!("/{PHONE_NUMBER_ID}/messages")))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "messaging_product": "whatsapp",
            "contacts": [{"input": SENDER_PHONE, "wa_id": SENDER_PHONE}],
            "messages": [{"id": "wamid.OUT_BIND_M2"}],
        })))
        .mount(&cloud_api)
        .await;

    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        database_path: fresh_db_path(),
        ..ServerConfig::default()
    };
    let mut state =
        DefaultServerDependencies::new(config.clone()).await.expect("deps").into_state();

    seed_whatsapp_install(
        state.channel_store.as_ref(),
        state.chat_org_installs.as_ref(),
        true,  // hint flag enabled — but /bind is a command path so it doesn't matter
        None,
    )
    .await;

    let api_client =
        Arc::new(RealWhatsAppApiClient::new().with_base_url(cloud_api.uri()));
    state.whatsapp_api_per_row = Some(Arc::new(SingleWhatsAppClientResolver {
        client: api_client.clone(),
    }));

    let inner = ScriptedWhatsAppDispatcher::new(REPLY_BODY);
    let production = ProductionWhatsAppDispatcher::new(
        inner.clone(),
        state.start_token_signer.clone(),
        state.start_token_seen.clone(),
        state.chat_bindings.clone(),
        state.chat_org_installs.clone(),
        state.whatsapp_session_tracker.clone(),
    );
    state.whatsapp_dispatcher = Some(production);

    let server = Server::with_state(config, state.clone()).await.expect("server");
    let bound = server.bind().await.expect("bind");
    let addr = bound.local_addr();
    let serve = tokio::spawn(async move {
        let _ = bound.serve().await;
    });

    // POST /chat/start-tokens with network=whatsapp.
    let http = reqwest::Client::new();
    let resp = http
        .post(format!("http://{addr}/api/v1/chat/start-tokens"))
        .json(&serde_json::json!({"network": "whatsapp"}))
        .send()
        .await
        .expect("POST start-tokens");
    assert_eq!(
        resp.status().as_u16(),
        200,
        "POST /chat/start-tokens(whatsapp) returns 200"
    );
    let body: serde_json::Value = resp.json().await.expect("start-tokens json");
    let token = body
        .get("token")
        .and_then(|v| v.as_str())
        .expect("response carries token")
        .to_string();
    let deep_link = body
        .get("deep_link")
        .and_then(|v| v.as_str())
        .expect("response carries wa.me deep_link")
        .to_string();
    assert!(
        deep_link.starts_with("https://wa.me/"),
        "deep_link points at wa.me; got {deep_link}"
    );
    assert!(
        deep_link.contains("text=") && deep_link.contains("bind"),
        "deep_link carries /bind text param; got {deep_link}"
    );
    let instructions = body
        .get("instructions")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    assert!(
        !instructions.is_empty(),
        "instructions present in response"
    );

    // Bump the session window so the confirmation reply goes out as
    // text (not template) — the M2 test isolates the session-window
    // fallback to its own dedicated test.
    state
        .whatsapp_session_tracker
        .record_inbound(SENDER_PHONE, chrono::Utc::now().timestamp());

    // POST the webhook with body "/bind <token>" from SENDER_PHONE.
    let envelope = text_message_envelope(
        "wamid.BIND_M2_001",
        &format!("/bind {token}"),
        SENDER_PHONE,
        chrono::Utc::now().timestamp(),
    );
    let body_bytes = serde_json::to_vec(&envelope).expect("serialize");
    let sig = sign_for_test(&body_bytes);
    let url = format!("http://{addr}/api/v1/chat/whatsapp/webhook/{WEBHOOK_SECRET}");
    let resp = http
        .post(&url)
        .header(WHATSAPP_SIGNATURE_HEADER, &sig)
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .body(body_bytes)
        .send()
        .await
        .expect("post webhook");
    assert_eq!(resp.status().as_u16(), 200);

    // Wait for the binding row.
    let bindings_store = state.chat_bindings.clone();
    let bound = wait_until(Duration::from_secs(10), || {
        let store = bindings_store.clone();
        async move {
            store
                .get_active("whatsapp", SENDER_PHONE)
                .await
                .ok()
                .flatten()
                .map(|b| b.is_active())
                .unwrap_or(false)
        }
    })
    .await;
    assert!(bound, "expected chat_user_bindings row for {SENDER_PHONE}");

    // Inner dispatcher MUST NOT see the /bind command.
    assert_eq!(
        inner.seen().len(),
        0,
        "/bind is a command — inner dispatcher must not be invoked"
    );

    // Confirmation reply observed in wiremock.
    let recorded_ok = wait_until(Duration::from_secs(10), || {
        let mock = &cloud_api;
        async move {
            let recorded = mock.received_requests().await.unwrap_or_default();
            recorded.iter().any(|r| {
                let body_text = String::from_utf8_lossy(&r.body);
                body_text.contains(SENDER_PHONE) && body_text.contains("\"text\"")
            })
        }
    })
    .await;
    assert!(recorded_ok, "expected confirmation text reply in wiremock");

    serve.abort();
}

// ---------------------------------------------------------------------------
// 3. whatsapp_user_bind_rejects_replayed_token
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn whatsapp_user_bind_rejects_replayed_token() {
    let _ = tracing_subscriber::fmt::try_init();

    let cloud_api = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path(format!("/{PHONE_NUMBER_ID}/messages")))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "messaging_product": "whatsapp",
            "contacts": [{"input": SENDER_PHONE, "wa_id": SENDER_PHONE}],
            "messages": [{"id": "wamid.OUT_REPLAY_M2"}],
        })))
        // Crucially: only ONE outbound POST allowed across the test.
        .expect(1)
        .mount(&cloud_api)
        .await;

    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        database_path: fresh_db_path(),
        ..ServerConfig::default()
    };
    let mut state =
        DefaultServerDependencies::new(config.clone()).await.expect("deps").into_state();
    seed_whatsapp_install(
        state.channel_store.as_ref(),
        state.chat_org_installs.as_ref(),
        false,
        None,
    )
    .await;

    let api_client =
        Arc::new(RealWhatsAppApiClient::new().with_base_url(cloud_api.uri()));
    state.whatsapp_api_per_row = Some(Arc::new(SingleWhatsAppClientResolver {
        client: api_client.clone(),
    }));

    let inner = ScriptedWhatsAppDispatcher::new(REPLY_BODY);
    let production = ProductionWhatsAppDispatcher::new(
        inner.clone(),
        state.start_token_signer.clone(),
        state.start_token_seen.clone(),
        state.chat_bindings.clone(),
        state.chat_org_installs.clone(),
        state.whatsapp_session_tracker.clone(),
    );
    state.whatsapp_dispatcher = Some(production);

    let server = Server::with_state(config, state.clone()).await.expect("server");
    let bound = server.bind().await.expect("bind");
    let addr = bound.local_addr();
    let serve = tokio::spawn(async move {
        let _ = bound.serve().await;
    });

    // Mint a /bind token directly via the StartTokenSigner so we can
    // re-use the same JTI for the replay attempt.
    let now = chrono::Utc::now().timestamp();
    let claims = StartTokenClaims {
        network: "whatsapp".to_string(),
        tenant_id: DEFAULT_TENANT_ID.to_string(),
        ah_user_id: "user-alice".to_string(),
        scope: CHAT_USER_BIND_SCOPE.to_string(),
        exp: now + 600,
        iat: now,
        jti: ah_bot_manager::fresh_jti(),
        bot_channel_id: None,
        workspace_id: None,
    };
    let token = state.start_token_signer.sign(&claims).expect("sign");

    // Bump session window so reply path uses text not template.
    state.whatsapp_session_tracker.record_inbound(SENDER_PHONE, now);

    // First delivery — bind succeeds, confirmation reply goes out.
    let envelope1 = text_message_envelope(
        "wamid.REPLAY_M2_001",
        &format!("/bind {token}"),
        SENDER_PHONE,
        now,
    );
    let body1 = serde_json::to_vec(&envelope1).expect("serialize 1");
    let sig1 = sign_for_test(&body1);
    let http = reqwest::Client::new();
    let url = format!("http://{addr}/api/v1/chat/whatsapp/webhook/{WEBHOOK_SECRET}");
    let resp1 = http
        .post(&url)
        .header(WHATSAPP_SIGNATURE_HEADER, &sig1)
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .body(body1)
        .send()
        .await
        .expect("post 1");
    assert_eq!(resp1.status().as_u16(), 200);

    // Wait for first binding + first outbound.
    let bindings_store = state.chat_bindings.clone();
    let bound1 = wait_until(Duration::from_secs(10), || {
        let store = bindings_store.clone();
        async move {
            store
                .get_active("whatsapp", SENDER_PHONE)
                .await
                .ok()
                .flatten()
                .map(|b| b.is_active())
                .unwrap_or(false)
        }
    })
    .await;
    assert!(bound1, "first /bind must succeed");
    let recorded_first = wait_until(Duration::from_secs(10), || {
        let mock = &cloud_api;
        async move {
            !mock.received_requests().await.unwrap_or_default().is_empty()
        }
    })
    .await;
    assert!(recorded_first, "first confirmation reply observed");

    // Second delivery — same token, different wamid (so the
    // chat_webhook_deliveries dedup does NOT block it; the JTI seen-
    // set must catch the replay).
    let envelope2 = text_message_envelope(
        "wamid.REPLAY_M2_002",
        &format!("/bind {token}"),
        SENDER_PHONE,
        now + 1,
    );
    let body2 = serde_json::to_vec(&envelope2).expect("serialize 2");
    let sig2 = sign_for_test(&body2);
    let resp2 = http
        .post(&url)
        .header(WHATSAPP_SIGNATURE_HEADER, &sig2)
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .body(body2)
        .send()
        .await
        .expect("post 2");
    assert_eq!(resp2.status().as_u16(), 200);

    // Give the runtime a moment for any mis-fired outbound to land.
    tokio::time::sleep(Duration::from_millis(400)).await;

    // wiremock's `.expect(1)` will flag a second POST during drop.
    let recorded = cloud_api.received_requests().await.unwrap_or_default();
    assert_eq!(
        recorded.len(),
        1,
        "replayed /bind must NOT trigger a second outbound (got {} requests)",
        recorded.len()
    );

    // Still exactly one active binding.
    let listed = state
        .chat_bindings
        .list_for_user("user-alice", Some("whatsapp"), None)
        .await
        .expect("list");
    let active_count = listed.iter().filter(|b| b.is_active()).count();
    assert_eq!(
        active_count, 1,
        "exactly one active binding after the replay attempt"
    );

    serve.abort();
}

// ---------------------------------------------------------------------------
// 4. whatsapp_unbound_sender_gets_hint
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn whatsapp_unbound_sender_gets_hint() {
    let _ = tracing_subscriber::fmt::try_init();

    // Two sub-cases: send_unbound_hint=true → hint reply observed;
    // send_unbound_hint=false → silent drop (no outbound).
    for hint_enabled in [true, false] {
        let cloud_api = MockServer::start().await;
        let expected_outbound = if hint_enabled { 1 } else { 0 };
        Mock::given(method("POST"))
            .and(path(format!("/{PHONE_NUMBER_ID}/messages")))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "messaging_product": "whatsapp",
                "contacts": [{"input": SENDER_PHONE, "wa_id": SENDER_PHONE}],
                "messages": [{"id": "wamid.OUT_HINT_M2"}],
            })))
            .expect(expected_outbound)
            .mount(&cloud_api)
            .await;

        let config = ServerConfig {
            bind_addr: "127.0.0.1:0".parse().unwrap(),
            database_path: fresh_db_path(),
            ..ServerConfig::default()
        };
        let mut state =
            DefaultServerDependencies::new(config.clone()).await.expect("deps").into_state();
        seed_whatsapp_install(
            state.channel_store.as_ref(),
            state.chat_org_installs.as_ref(),
            hint_enabled,
            None,
        )
        .await;

        let api_client =
            Arc::new(RealWhatsAppApiClient::new().with_base_url(cloud_api.uri()));
        state.whatsapp_api_per_row = Some(Arc::new(SingleWhatsAppClientResolver {
            client: api_client.clone(),
        }));
        let inner = ScriptedWhatsAppDispatcher::new(REPLY_BODY);
        let production = ProductionWhatsAppDispatcher::new(
            inner.clone(),
            state.start_token_signer.clone(),
            state.start_token_seen.clone(),
            state.chat_bindings.clone(),
            state.chat_org_installs.clone(),
            state.whatsapp_session_tracker.clone(),
        );
        state.whatsapp_dispatcher = Some(production);

        let server = Server::with_state(config, state.clone()).await.expect("server");
        let bound = server.bind().await.expect("bind");
        let addr = bound.local_addr();
        let serve = tokio::spawn(async move {
            let _ = bound.serve().await;
        });

        let now = chrono::Utc::now().timestamp();
        // Bump the session window so the hint goes out as text not template.
        state.whatsapp_session_tracker.record_inbound(SENDER_PHONE, now);

        let envelope = text_message_envelope(
            &format!("wamid.UNBOUND_M2_{}", if hint_enabled { 'T' } else { 'F' }),
            "hello agent",
            SENDER_PHONE,
            now,
        );
        let body_bytes = serde_json::to_vec(&envelope).expect("serialize");
        let sig = sign_for_test(&body_bytes);
        let url = format!("http://{addr}/api/v1/chat/whatsapp/webhook/{WEBHOOK_SECRET}");
        let http = reqwest::Client::new();
        let resp = http
            .post(&url)
            .header(WHATSAPP_SIGNATURE_HEADER, &sig)
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .body(body_bytes)
            .send()
            .await
            .expect("post webhook");
        assert_eq!(resp.status().as_u16(), 200);

        // Give the runtime time to dispatch.
        tokio::time::sleep(Duration::from_millis(400)).await;

        let recorded = cloud_api.received_requests().await.unwrap_or_default();
        if hint_enabled {
            assert_eq!(
                recorded.len(),
                1,
                "hint enabled — exactly one outbound hint reply"
            );
            let body_text = String::from_utf8_lossy(&recorded[0].body);
            assert!(
                body_text.contains("bind") || body_text.to_ascii_lowercase().contains("not yet bound"),
                "outbound body must mention bind/binding instructions; got {body_text}"
            );
        } else {
            assert_eq!(
                recorded.len(),
                0,
                "hint disabled — silent drop (no outbound)"
            );
        }

        // No binding row inserted in either branch.
        let row = state
            .chat_bindings
            .get_active("whatsapp", SENDER_PHONE)
            .await
            .expect("get_active");
        assert!(row.is_none(), "no binding row for unbound sender");

        // Inner dispatcher MUST NOT have been invoked.
        assert_eq!(
            inner.seen().len(),
            0,
            "inner dispatcher must not see unbound senders"
        );

        serve.abort();
    }
}

// ---------------------------------------------------------------------------
// 5. whatsapp_session_window_falls_back_to_template
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn whatsapp_session_window_falls_back_to_template() {
    let _ = tracing_subscriber::fmt::try_init();

    let cloud_api = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path(format!("/{PHONE_NUMBER_ID}/messages")))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "messaging_product": "whatsapp",
            "contacts": [{"input": SENDER_PHONE, "wa_id": SENDER_PHONE}],
            "messages": [{"id": "wamid.OUT_TEMPLATE_M2"}],
        })))
        .mount(&cloud_api)
        .await;

    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        database_path: fresh_db_path(),
        ..ServerConfig::default()
    };
    let mut state =
        DefaultServerDependencies::new(config.clone()).await.expect("deps").into_state();

    seed_whatsapp_install(
        state.channel_store.as_ref(),
        state.chat_org_installs.as_ref(),
        false,
        Some("agent_reply_template"),
    )
    .await;

    let api_client =
        Arc::new(RealWhatsAppApiClient::new().with_base_url(cloud_api.uri()));
    state.whatsapp_api_per_row = Some(Arc::new(SingleWhatsAppClientResolver {
        client: api_client.clone(),
    }));

    let inner = ScriptedWhatsAppDispatcher::new(REPLY_BODY);
    let production = ProductionWhatsAppDispatcher::new(
        inner.clone(),
        state.start_token_signer.clone(),
        state.start_token_seen.clone(),
        state.chat_bindings.clone(),
        state.chat_org_installs.clone(),
        state.whatsapp_session_tracker.clone(),
    );
    state.whatsapp_dispatcher = Some(production);

    let server = Server::with_state(config, state.clone()).await.expect("server");
    let bound = server.bind().await.expect("bind");
    let addr = bound.local_addr();
    let serve = tokio::spawn(async move {
        let _ = bound.serve().await;
    });

    // Pre-bind the sender so the dispatcher routes the inbound to
    // the inner agent path (instead of the bind/unbound branches).
    state
        .chat_bindings
        .upsert(
            "whatsapp",
            SENDER_PHONE,
            SENDER_PHONE,
            DEFAULT_TENANT_ID,
            "user-alice",
        )
        .await
        .expect("pre-bind");

    // Wind the session tracker back to >24h ago.  The webhook's
    // record_inbound bumps the value AFTER we set it; we work around
    // by sending the inbound with a stale timestamp and immediately
    // resetting via an explicit force.  Simpler: send the webhook
    // with a 25h-old timestamp — the session_tracker.record_inbound
    // call inside the chat_webhook handler records exactly that
    // stale value, so by the time the dispatcher's outbound runs,
    // the window is already expired.
    let now = chrono::Utc::now().timestamp();
    let stale = now - (25 * 3600);

    let envelope = text_message_envelope(
        "wamid.TEMPLATE_M2_001",
        "hello after 25h",
        SENDER_PHONE,
        stale,
    );
    let body_bytes = serde_json::to_vec(&envelope).expect("serialize");
    let sig = sign_for_test(&body_bytes);
    let url = format!("http://{addr}/api/v1/chat/whatsapp/webhook/{WEBHOOK_SECRET}");
    let http = reqwest::Client::new();
    let resp = http
        .post(&url)
        .header(WHATSAPP_SIGNATURE_HEADER, &sig)
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .body(body_bytes)
        .send()
        .await
        .expect("post webhook");
    assert_eq!(resp.status().as_u16(), 200);

    // Wait for inner + outbound.
    let recorded_ok = wait_until(Duration::from_secs(10), || {
        let mock = &cloud_api;
        let inner = inner.clone();
        async move {
            !inner.seen().is_empty()
                && !mock.received_requests().await.unwrap_or_default().is_empty()
        }
    })
    .await;
    assert!(recorded_ok, "inner dispatcher fired + wiremock recorded outbound");

    let recorded = cloud_api.received_requests().await.expect("recorded");
    assert_eq!(recorded.len(), 1, "exactly one outbound POST");
    let body_text = String::from_utf8_lossy(&recorded[0].body);
    let body_json: serde_json::Value =
        serde_json::from_slice(&recorded[0].body).expect("outbound body is JSON");
    assert_eq!(
        body_json.get("type").and_then(|v| v.as_str()),
        Some("template"),
        "outside-window outbound must be type=template (got body: {body_text})"
    );
    let template_obj = body_json
        .get("template")
        .expect("template payload present");
    assert_eq!(
        template_obj.get("name").and_then(|v| v.as_str()),
        Some("agent_reply_template"),
        "template name matches the configured agent_reply_template"
    );
    let params = template_obj
        .pointer("/components/0/parameters")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    assert!(
        !params.is_empty(),
        "template carries body parameter(s)"
    );
    let param_text = params[0].get("text").and_then(|v| v.as_str()).unwrap_or("");
    assert_eq!(
        param_text, REPLY_BODY,
        "template body parameter carries the agent's reply text"
    );

    // Sanity: no message with TOP-LEVEL type=text was sent.  Substring
    // matching against the raw body is brittle here because the template
    // body itself nests `{"type":"text", "text": "<reply>"}` inside the
    // parameters array — so we parse each recorded body and check the
    // outer-most `type` field only.
    let text_outbound = recorded
        .iter()
        .filter(|r| {
            serde_json::from_slice::<serde_json::Value>(&r.body)
                .ok()
                .and_then(|v| {
                    v.get("type")
                        .and_then(|t| t.as_str())
                        .map(|s| s == "text")
                })
                .unwrap_or(false)
        })
        .count();
    assert_eq!(
        text_outbound, 0,
        "outside-window: NO top-level type=text POSTs allowed"
    );

    serve.abort();
}
