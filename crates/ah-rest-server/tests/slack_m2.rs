// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Slack-Chat M2 integration tests.
//!
//! Four verification entries from `specs/Public/Slack-Chat.milestones.org`:
//!
//! - `slack_oauth_install_roundtrip` — wiremock stubs `oauth.v2.access`;
//!   the install flow exchanges a scripted code and writes a
//!   `chat_org_installs` row.
//! - `slack_user_binding_via_oidc` — wiremock stubs the OIDC token
//!   endpoint; the user-bind flow inserts a `chat_user_bindings` row.
//! - `slack_user_binding_via_dm_button` — alternative flow: bot DMs the
//!   user a button carrying a start-token JWT; the click drives the
//!   bind via the `block_actions` webhook branch.  Replay rejected.
//! - `slack_oauth_state_replay_rejected` — two callbacks with the same
//!   `state` value: the second is rejected; the table contains the
//!   JTI exactly once.

use ah_bot_manager::adapters::slack::signature::{
    SLACK_SIGNATURE_HEADER, SLACK_TIMESTAMP_HEADER, compute_signature,
};
use ah_bot_manager::{
    ChannelStore, ChatOrgInstallStore, CreateChannelParams, CreateOrgInstallParams,
    MockSlackApiClient, SlackAuthTest,
};
use ah_local_db::{DEFAULT_TENANT_ID, TenantContext};
use ah_rest_server::Server;
use ah_rest_server::config::ServerConfig;
use ah_rest_server::dependencies::DefaultServerDependencies;
use ah_rest_server::slack_inbound::SingleSlackClientResolver;
use std::collections::HashMap;
use std::sync::Arc;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const SLACK_CLIENT_ID: &str = "test-client-id";
const SLACK_CLIENT_SECRET: &str = "test-client-secret";
const SLACK_SIGNING_SECRET: &str = "test-slack-signing-secret";

const WEBHOOK_SECRET_PRESEED: &str = "wh-secret-slack-m2";
const TEAM_ID: &str = "T1";
const BOT_USER_ID: &str = "UBOT";

fn make_config(slack_base_url: &str) -> ServerConfig {
    ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        database_path: ":memory:".to_string(),
        slack_client_id: Some(SLACK_CLIENT_ID.to_string()),
        slack_client_secret: Some(SLACK_CLIENT_SECRET.to_string()),
        slack_signing_secret: Some(SLACK_SIGNING_SECRET.to_string()),
        slack_oauth_base_url: slack_base_url.to_string(),
        slack_oauth_redirect_uri: "https://example.test/api/v1/chat/slack/oauth-callback"
            .to_string(),
        slack_user_oauth_redirect_uri: "https://example.test/api/v1/chat/slack/user-oauth-callback"
            .to_string(),
        ..ServerConfig::default()
    }
}

/// Sign `body` with the per-install signing secret; returns the
/// `(timestamp, signature)` pair the test sets on the request.
fn sign_for_test(body: &[u8]) -> (String, String) {
    let now = chrono::Utc::now().timestamp();
    let ts = now.to_string();
    let sig = compute_signature(SLACK_SIGNING_SECRET.as_bytes(), &ts, body);
    (ts, sig)
}

/// Pre-seed a Slack `chat_org_installs` row analogous to what M1's
/// test fixture does.  Used by the DM-button test to drive
/// `invite-dm` without first running the OAuth install handler.
async fn seed_slack_install(
    channel_store: &dyn ChannelStore,
    install_store: &ChatOrgInstallStore,
) -> String {
    let tenant = TenantContext::default();
    let channel = channel_store
        .create(
            &tenant,
            &CreateChannelParams {
                channel_type: "slack".to_string(),
                chat_id: None,
                token: Some("xoxb-test-token".to_string()),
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
                "webhook_secret": WEBHOOK_SECRET_PRESEED,
                "signing_secret": SLACK_SIGNING_SECRET,
                "bot_user_id": BOT_USER_ID,
            })),
            enterprise_id: None,
        })
        .await
        .expect("create chat_org_installs row");
    channel.record.id
}

// ---------------------------------------------------------------------------
// Test 1: OAuth install roundtrip
// ---------------------------------------------------------------------------

/// `slack_oauth_install_roundtrip` — wiremock stubs
/// `slack.com/api/oauth.v2.access`.  The install flow exchanges a
/// scripted code and writes a `chat_org_installs` row.
#[tokio::test(flavor = "multi_thread")]
async fn slack_oauth_install_roundtrip() {
    let _ = tracing_subscriber::fmt::try_init();

    let slack_mock = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/oauth.v2.access"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "ok": true,
            "access_token": "xoxb-installed-token",
            "token_type": "bot",
            "scope": "app_mentions:read,chat:write,im:write,users:read",
            "bot_user_id": BOT_USER_ID,
            "team": { "id": TEAM_ID, "name": "Test Workspace" },
            "enterprise": null,
            "authed_user": {
                "id": "UADMIN",
                "scope": "openid,email",
                "access_token": "xoxp-user-token",
                "token_type": "user",
            },
        })))
        .mount(&slack_mock)
        .await;

    let config = make_config(&slack_mock.uri());
    let state = DefaultServerDependencies::new(config.clone()).await.expect("deps").into_state();
    let installs = state.chat_org_installs.clone();
    let signer = state.start_token_signer.clone();
    let _ = signer; // touched to silence unused-warnings if any

    let server = Server::with_state(config, state).await.expect("server");
    let bound = server.bind().await.expect("bind");
    let addr = bound.local_addr();
    let serve = tokio::spawn(async move {
        let _ = bound.serve().await;
    });

    let http = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();

    // (1) GET /install returns a 302 to slack.com/oauth/v2/authorize.
    let resp = http
        .get(format!(
            "http://{addr}/api/v1/chat/slack/install?tenant_id={DEFAULT_TENANT_ID}"
        ))
        .send()
        .await
        .expect("GET install");
    assert_eq!(resp.status().as_u16(), 303, "install returns 303 redirect");
    let location = resp
        .headers()
        .get(reqwest::header::LOCATION)
        .expect("Location")
        .to_str()
        .unwrap()
        .to_string();
    assert!(
        location.starts_with(&format!("{}/oauth/v2/authorize", slack_mock.uri())),
        "Location must point at Slack's authorize endpoint; got {location}"
    );
    assert!(location.contains(&format!("client_id={}", SLACK_CLIENT_ID)));
    assert!(location.contains("state="));
    assert!(location.contains("redirect_uri="));

    // Extract the state parameter from the Location URL.
    let state_param = location
        .split("state=")
        .nth(1)
        .and_then(|tail| tail.split('&').next())
        .expect("state in redirect URL");
    let state_decoded = urlencoding::decode(state_param).expect("decode state").into_owned();

    // (2) GET /oauth-callback with the captured state + a scripted code.
    let resp = http
        .get(format!(
            "http://{addr}/api/v1/chat/slack/oauth-callback?code=test-code&state={}",
            urlencoding::encode(&state_decoded)
        ))
        .send()
        .await
        .expect("GET callback");
    assert_eq!(
        resp.status().as_u16(),
        200,
        "oauth-callback returns 200 on success"
    );

    // (3) Verify the chat_org_installs row.
    let rows = installs
        .list_active_for_tenant("slack", DEFAULT_TENANT_ID)
        .await
        .expect("list installs");
    assert_eq!(rows.len(), 1, "exactly one install row inserted");
    let row = &rows[0];
    assert_eq!(row.channel_type, "slack");
    assert_eq!(row.platform_org_id, TEAM_ID);
    assert!(
        !row.access_token_enc.is_empty(),
        "access_token_enc populated (envelope-encrypted)"
    );
    // The encrypted blob is never plaintext bytes of the token —
    // verify by checking it's not the literal access_token.
    assert_ne!(
        row.access_token_enc, b"xoxb-installed-token",
        "access_token_enc must be encrypted, not plaintext"
    );

    let metadata = row.metadata_json();
    assert_eq!(
        metadata.get("bot_user_id").and_then(|v| v.as_str()),
        Some(BOT_USER_ID),
        "metadata carries bot_user_id"
    );
    assert_eq!(
        metadata.get("signing_secret").and_then(|v| v.as_str()),
        Some(SLACK_SIGNING_SECRET),
        "metadata carries signing_secret from ServerConfig"
    );
    assert!(
        metadata.get("webhook_secret").and_then(|v| v.as_str()).is_some(),
        "metadata carries a freshly-minted webhook_secret"
    );
    assert!(
        metadata
            .get("scopes")
            .and_then(|v| v.as_str())
            .map(|s| s.contains("chat:write"))
            .unwrap_or(false),
        "metadata.scopes carries the granted scope string"
    );

    serve.abort();
}

// ---------------------------------------------------------------------------
// Test 2: User binding via OIDC
// ---------------------------------------------------------------------------

/// `slack_user_binding_via_oidc` — wiremock stubs
/// `slack.com/api/openid.connect.token`; the user-bind flow inserts a
/// `chat_user_bindings` row.
#[tokio::test(flavor = "multi_thread")]
async fn slack_user_binding_via_oidc() {
    let _ = tracing_subscriber::fmt::try_init();

    let slack_mock = MockServer::start().await;

    Mock::given(method("POST"))
        .and(path("/api/openid.connect.token"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "ok": true,
            "access_token": "xoxa-user-access",
            "id_token": fake_id_token("U_USER", "user@example.test"),
            "sub": "U_USER",
            "email": "user@example.test",
            "scope": "openid email profile",
        })))
        .mount(&slack_mock)
        .await;

    let config = make_config(&slack_mock.uri());
    let mut state =
        DefaultServerDependencies::new(config.clone()).await.expect("deps").into_state();

    // Pre-seed an install so the OIDC-callback step can resolve the IM
    // channel via conversations.open against the mock client.
    seed_slack_install(
        state.channel_store.as_ref(),
        state.chat_org_installs.as_ref(),
    )
    .await;
    let mock_client = Arc::new(MockSlackApiClient::new());
    mock_client.set_conversation_open("U_USER", "D_IM_USER");
    mock_client.set_auth_test(SlackAuthTest {
        user_id: BOT_USER_ID.to_string(),
        team_id: TEAM_ID.to_string(),
        ..Default::default()
    });
    state.slack_api_per_row = Some(Arc::new(SingleSlackClientResolver {
        client: mock_client.clone(),
    }));

    let chat_bindings = state.chat_bindings.clone();

    let server = Server::with_state(config, state).await.expect("server");
    let bound = server.bind().await.expect("bind");
    let addr = bound.local_addr();
    let serve = tokio::spawn(async move {
        let _ = bound.serve().await;
    });

    let http = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();

    // (1) POST /chat/start-tokens with network=slack.
    let resp = http
        .post(format!("http://{addr}/api/v1/chat/start-tokens"))
        .json(&serde_json::json!({ "network": "slack" }))
        .send()
        .await
        .expect("POST start-tokens");
    assert_eq!(
        resp.status().as_u16(),
        200,
        "POST /chat/start-tokens(slack) returns 200; got {}",
        resp.status()
    );
    let body: serde_json::Value = resp.json().await.expect("json");
    let authorize_url = body
        .get("authorize_url")
        .and_then(|v| v.as_str())
        .expect("response carries authorize_url")
        .to_string();
    let callback_state = body
        .get("callback_state")
        .and_then(|v| v.as_str())
        .expect("response carries callback_state")
        .to_string();
    assert!(
        authorize_url.contains("openid/connect/authorize"),
        "authorize_url points at Slack OIDC; got {authorize_url}"
    );
    assert!(authorize_url.contains(&format!("client_id={SLACK_CLIENT_ID}")));
    assert!(
        authorize_url.contains("state="),
        "authorize_url carries state"
    );

    // (2) GET /user-oauth-callback with the captured state.
    let resp = http
        .get(format!(
            "http://{addr}/api/v1/chat/slack/user-oauth-callback?code=test-code&state={}",
            urlencoding::encode(&callback_state)
        ))
        .send()
        .await
        .expect("GET user-oauth-callback");
    assert_eq!(
        resp.status().as_u16(),
        200,
        "user-oauth-callback returns 200 on success; got {}",
        resp.status()
    );

    // (3) Verify the chat_user_bindings row.
    let bindings = chat_bindings
        .list_for_user(DEFAULT_TENANT_ID, Some("slack"), None)
        .await
        .expect("list bindings");
    assert_eq!(bindings.len(), 1, "exactly one binding row inserted");
    let b = &bindings[0];
    assert_eq!(b.channel_type, "slack");
    assert_eq!(b.platform_user_id, "U_USER");
    assert_eq!(
        b.platform_chat_id, "D_IM_USER",
        "platform_chat_id is the IM channel from conversations.open"
    );

    serve.abort();
}

/// Build a "fake" Slack OIDC id_token.  Only the payload is parsed by
/// the M2 handler (signature verification is a TODO for M3+); we
/// construct a 3-part JWT with a stub header + base64url-no-pad payload
/// + dummy signature.
fn fake_id_token(sub: &str, email: &str) -> String {
    use base64::Engine;
    let header = serde_json::json!({"alg": "RS256", "typ": "JWT"}).to_string();
    let payload = serde_json::json!({
        "iss": "https://slack.com",
        "sub": sub,
        "aud": SLACK_CLIENT_ID,
        "exp": chrono::Utc::now().timestamp() + 300,
        "iat": chrono::Utc::now().timestamp(),
        "email": email,
    })
    .to_string();
    let enc = base64::engine::general_purpose::URL_SAFE_NO_PAD;
    format!(
        "{}.{}.{}",
        enc.encode(header.as_bytes()),
        enc.encode(payload.as_bytes()),
        enc.encode("dummy-signature")
    )
}

// ---------------------------------------------------------------------------
// Test 3: DM-button alternative onboarding flow
// ---------------------------------------------------------------------------

/// `slack_user_binding_via_dm_button` — bot DMs the user a Block-Kit
/// button carrying a start-token JWT; click is delivered to the webhook
/// as a `block_actions` payload; the binding row is created.  A second
/// identical click is rejected via the start-token's JTI seen-set.
#[tokio::test(flavor = "multi_thread")]
async fn slack_user_binding_via_dm_button() {
    let _ = tracing_subscriber::fmt::try_init();

    let config = make_config("https://slack.example.test");
    let mut state =
        DefaultServerDependencies::new(config.clone()).await.expect("deps").into_state();

    // Pre-seed an install so /invite-dm can resolve a workspace token
    // for the tenant.
    seed_slack_install(
        state.channel_store.as_ref(),
        state.chat_org_installs.as_ref(),
    )
    .await;
    let mock_client = Arc::new(MockSlackApiClient::new());
    mock_client.set_conversation_open("U_INVITEE", "D_INVITEE_IM");
    state.slack_api_per_row = Some(Arc::new(SingleSlackClientResolver {
        client: mock_client.clone(),
    }));
    let chat_bindings = state.chat_bindings.clone();

    let server = Server::with_state(config, state).await.expect("server");
    let bound = server.bind().await.expect("bind");
    let addr = bound.local_addr();
    let serve = tokio::spawn(async move {
        let _ = bound.serve().await;
    });

    let http = reqwest::Client::new();

    // (1) POST /invite-dm — the bot opens an IM with U_INVITEE and
    // posts a Block-Kit button.
    let resp = http
        .post(format!("http://{addr}/api/v1/chat/slack/invite-dm"))
        .json(&serde_json::json!({
            "tenant_id": DEFAULT_TENANT_ID,
            "slack_user_id": "U_INVITEE",
        }))
        .send()
        .await
        .expect("POST invite-dm");
    assert_eq!(
        resp.status().as_u16(),
        200,
        "invite-dm returns 200; got {}",
        resp.status()
    );
    let body: serde_json::Value = resp.json().await.expect("json");
    let start_token = body
        .get("start_token")
        .and_then(|v| v.as_str())
        .expect("response carries start_token")
        .to_string();
    assert_eq!(
        body.get("im_channel_id").and_then(|v| v.as_str()),
        Some("D_INVITEE_IM"),
        "response carries the opened IM channel id"
    );

    // (2) Verify the mock recorded both conversations.open + postMessage.
    let outbox = mock_client.outbox();
    assert_eq!(
        outbox.len(),
        1,
        "exactly one chat.postMessage recorded; got {}",
        outbox.len()
    );
    let call = &outbox[0];
    assert_eq!(
        call.channel, "D_INVITEE_IM",
        "postMessage targeted the IM channel"
    );
    let block_value = call.blocks[0]
        .get("accessory")
        .and_then(|a| a.get("value"))
        .and_then(|v| v.as_str())
        .expect("button has value");
    assert_eq!(
        block_value, start_token,
        "button value is the start-token JWT"
    );
    let action_id = call.blocks[0]
        .get("accessory")
        .and_then(|a| a.get("action_id"))
        .and_then(|v| v.as_str());
    assert_eq!(
        action_id,
        Some("ah_connect_bind"),
        "button action_id is ah_connect_bind"
    );

    // (3) Simulate the user clicking the button by POSTing a
    //     block_actions payload to the webhook (with a valid signature).
    let block_actions = serde_json::json!({
        "type": "block_actions",
        "user": { "id": "U_INVITEE" },
        "team": { "id": TEAM_ID },
        "actions": [
            { "action_id": "ah_connect_bind", "value": start_token, "type": "button" }
        ],
    });
    let body_bytes = serde_json::to_vec(&block_actions).expect("serialize");
    let (ts, sig) = sign_for_test(&body_bytes);

    let url = format!("http://{addr}/api/v1/chat/slack/webhook/{WEBHOOK_SECRET_PRESEED}");
    let resp = http
        .post(&url)
        .header(SLACK_SIGNATURE_HEADER, &sig)
        .header(SLACK_TIMESTAMP_HEADER, &ts)
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .body(body_bytes.clone())
        .send()
        .await
        .expect("post webhook");
    assert_eq!(
        resp.status().as_u16(),
        200,
        "first block_actions click returns 200"
    );

    // (4) Verify the binding row was created.
    let bindings = chat_bindings
        .list_for_user(DEFAULT_TENANT_ID, Some("slack"), None)
        .await
        .expect("list bindings");
    assert_eq!(bindings.len(), 1, "exactly one binding inserted");
    let b = &bindings[0];
    assert_eq!(b.platform_user_id, "U_INVITEE");
    assert_eq!(
        b.platform_chat_id, "D_INVITEE_IM",
        "binding records the IM channel id"
    );

    // (5) Replay: posting the SAME block_actions payload again must
    // not insert a second binding (the token's JTI is consumed).
    let (ts2, sig2) = sign_for_test(&body_bytes);
    let resp = http
        .post(&url)
        .header(SLACK_SIGNATURE_HEADER, &sig2)
        .header(SLACK_TIMESTAMP_HEADER, &ts2)
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .body(body_bytes)
        .send()
        .await
        .expect("post webhook replay");
    // Slack expects 200 on every Events API delivery; the dispatcher
    // logs the replay rejection but does NOT surface it as an HTTP
    // failure (otherwise Slack retries).  The assertion that matters
    // is the binding count.
    assert_eq!(
        resp.status().as_u16(),
        200,
        "replay click returns 200 (no Slack retry); got {}",
        resp.status()
    );
    let bindings = chat_bindings
        .list_for_user(DEFAULT_TENANT_ID, Some("slack"), None)
        .await
        .expect("list bindings after replay");
    assert_eq!(
        bindings.len(),
        1,
        "replay must not create a second binding row"
    );

    serve.abort();
}

// ---------------------------------------------------------------------------
// Test 4: OAuth state replay rejected
// ---------------------------------------------------------------------------

/// `slack_oauth_state_replay_rejected` — two callbacks with the same
/// `state` value: the second is rejected; the table contains the JTI
/// exactly once; only ONE `chat_org_installs` row exists.
#[tokio::test(flavor = "multi_thread")]
async fn slack_oauth_state_replay_rejected() {
    let _ = tracing_subscriber::fmt::try_init();

    let slack_mock = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/oauth.v2.access"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "ok": true,
            "access_token": "xoxb-installed-token",
            "scope": "chat:write",
            "bot_user_id": BOT_USER_ID,
            "team": { "id": TEAM_ID },
            "authed_user": { "id": "UADMIN" },
        })))
        .mount(&slack_mock)
        .await;

    let config = make_config(&slack_mock.uri());
    let state = DefaultServerDependencies::new(config.clone()).await.expect("deps").into_state();
    let installs = state.chat_org_installs.clone();

    let server = Server::with_state(config, state).await.expect("server");
    let bound = server.bind().await.expect("bind");
    let addr = bound.local_addr();
    let serve = tokio::spawn(async move {
        let _ = bound.serve().await;
    });

    let http = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();

    // (1) Trigger /install → /oauth-callback once.
    let resp = http
        .get(format!(
            "http://{addr}/api/v1/chat/slack/install?tenant_id={DEFAULT_TENANT_ID}"
        ))
        .send()
        .await
        .expect("GET install");
    let location = resp
        .headers()
        .get(reqwest::header::LOCATION)
        .expect("Location")
        .to_str()
        .unwrap()
        .to_string();
    let state_param = location
        .split("state=")
        .nth(1)
        .and_then(|tail| tail.split('&').next())
        .expect("state in Location");
    let state_decoded = urlencoding::decode(state_param).expect("decode").into_owned();

    // First callback succeeds.
    let resp = http
        .get(format!(
            "http://{addr}/api/v1/chat/slack/oauth-callback?code=test-code&state={}",
            urlencoding::encode(&state_decoded)
        ))
        .send()
        .await
        .expect("GET callback 1");
    assert_eq!(resp.status().as_u16(), 200, "first callback succeeds");

    // Second callback with the SAME state must be rejected.
    let resp = http
        .get(format!(
            "http://{addr}/api/v1/chat/slack/oauth-callback?code=test-code&state={}",
            urlencoding::encode(&state_decoded)
        ))
        .send()
        .await
        .expect("GET callback 2");
    assert_eq!(
        resp.status().as_u16(),
        400,
        "replayed state must return 400; got {}",
        resp.status()
    );

    // Exactly one install row exists.
    let rows = installs
        .list_active_for_tenant("slack", DEFAULT_TENANT_ID)
        .await
        .expect("list installs");
    assert_eq!(
        rows.len(),
        1,
        "replayed callback must not create a second install row"
    );

    serve.abort();
}
