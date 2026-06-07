// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Zulip-Channel M2 integration tests.
//!
//! Five verification entries from `specs/Public/Zulip-Channel.milestones.org`:
//!
//! 1. `zulip_install_validates_api_key` — POST `/chat/zulip/install`
//!    calls the realm's `GET /api/v1/users/me`; valid creds → 200 +
//!    row; invalid creds (wiremock 401) → 400 + no row.
//! 2. `zulip_user_bind_via_dm_token` — POST `/chat/start-tokens`
//!    mints a `/bind` token; a webhook DM with body `/bind <token>`
//!    inserts a `chat_user_bindings` row + sends a confirmation DM.
//! 3. `zulip_stream_flow_a_token_bind` — mint a project-bind token;
//!    webhook with stream message `@**bot** /connect <token>` inserts
//!    a `chat_room_bindings` row for the stream.
//! 4. `zulip_stream_flow_b_workspace_picker` — bound user posts bare
//!    `@**bot** /connect` in a stream; bot DMs a numbered picker;
//!    follow-up DM `/connect 2` inserts the binding.
//! 5. `zulip_per_topic_override` — with
//!    `allow_per_topic_bindings=true`, topic-specific bindings
//!    override the stream-level binding when the inbound's topic
//!    matches.
//!
//! ## Test infrastructure deviation
//!
//! Per `crates/ah-bot-manager/src/adapters/zulip/mod.rs`, these tests
//! use [`wiremock`] in place of a real Zulip subprocess.  Documented
//! in M1's status file; carried through M2.

#![allow(clippy::too_many_lines)]

use ah_bot_manager::{
    CHAT_PROJECT_BIND_SCOPE, ChannelStore, ChatOrgInstallStore, CreateChannelParams,
    CreateOrgInstallParams, JtiSeenSet, RealZulipApiClient, StartTokenClaims, ZULIP_CHANNEL_TYPE,
};
use ah_local_db::{DEFAULT_TENANT_ID, TenantContext};
use ah_rest_server::Server;
use ah_rest_server::channel_inbound::{WorkspaceChoice, WorkspaceListLookup};
use ah_rest_server::config::ServerConfig;
use ah_rest_server::dependencies::DefaultServerDependencies;
use ah_rest_server::zulip_inbound::{
    ProductionZulipDispatcher, ScriptedZulipDispatcher, SingleZulipClientResolver,
    ZULIP_BIND_SUCCESS_PREFIX, ZULIP_CONNECT_SUCCESS_PREFIX,
};
use std::collections::HashMap;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

// ---------------------------------------------------------------------------
// Constants
// ---------------------------------------------------------------------------

const WEBHOOK_SECRET: &str = "wh-secret-zulip-m2";
const BOT_EMAIL: &str = "ah-bot@acme.zulipchat.com";
const BOT_API_KEY: &str = "ZULIPAPIKEY40CHARSXXXXXXXXXXXXXXXXXXXX99";
const BOT_FULL_NAME: &str = "Agent Harbor";
const BOT_USER_ID: u64 = 42;

const REPLY_BODY: &str = "Acknowledged - scripted Zulip M2 reply.";

// ---------------------------------------------------------------------------
// Test isolation helpers
// ---------------------------------------------------------------------------

static DB_COUNTER: AtomicU64 = AtomicU64::new(0);

fn fresh_db_path() -> String {
    let pid = std::process::id();
    let n = DB_COUNTER.fetch_add(1, Ordering::SeqCst);
    let p = std::env::temp_dir().join(format!("ah_zulip_m2_{pid}_{n}.sqlite"));
    let _ = std::fs::remove_file(&p);
    format!("sqlite:{}", p.display())
}

// ---------------------------------------------------------------------------
// Seeding helpers
// ---------------------------------------------------------------------------

/// Seed a `channels` row + matching Zulip `chat_org_installs` row.
/// `realm_base_url` points at the wiremock instance so outbound POSTs
/// to `/api/v1/messages` land on the test's mock server.
async fn seed_zulip_install(
    channel_store: &dyn ChannelStore,
    install_store: &ChatOrgInstallStore,
    realm_base_url: &str,
    allow_per_topic: bool,
) {
    let tenant = TenantContext::default();
    let channel = channel_store
        .create(
            &tenant,
            &CreateChannelParams {
                channel_type: ZULIP_CHANNEL_TYPE.to_string(),
                chat_id: None,
                token: Some(BOT_API_KEY.to_string()),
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
            channel_type: ZULIP_CHANNEL_TYPE.to_string(),
            platform_org_id: realm_base_url.to_string(),
            platform_base_url: Some(realm_base_url.to_string()),
            access_token_enc: BOT_API_KEY.as_bytes().to_vec(),
            tenant_id: DEFAULT_TENANT_ID.to_string(),
            installed_by_ah_user_id: "installer".to_string(),
            install_metadata: Some(serde_json::json!({
                "webhook_secret": WEBHOOK_SECRET,
                "bot_email": BOT_EMAIL,
                "bot_full_name": BOT_FULL_NAME,
                "bot_user_id": BOT_USER_ID,
                "allow_per_topic_bindings": allow_per_topic,
            })),
            enterprise_id: None,
        })
        .await
        .expect("create chat_org_installs row");
}

fn stream_message_envelope(
    message_id: u64,
    stream_id: u64,
    stream_name: &str,
    topic: &str,
    sender_id: u64,
    sender_email: &str,
    content: &str,
) -> serde_json::Value {
    serde_json::json!({
        "bot_email": BOT_EMAIL,
        "trigger": "mention",
        "message": {
            "id": message_id,
            "sender_id": sender_id,
            "sender_email": sender_email,
            "sender_full_name": "Alice Adams",
            "stream_id": stream_id,
            "display_recipient": stream_name,
            "subject": topic,
            "content": content,
            "type": "stream",
            "timestamp": 1_700_000_000,
        }
    })
}

fn dm_envelope(
    message_id: u64,
    sender_id: u64,
    sender_email: &str,
    body: &str,
) -> serde_json::Value {
    serde_json::json!({
        "bot_email": BOT_EMAIL,
        "trigger": "private_message",
        "message": {
            "id": message_id,
            "sender_id": sender_id,
            "sender_email": sender_email,
            "sender_full_name": "Alice Adams",
            "display_recipient": [
                {"id": sender_id, "email": sender_email, "full_name": "Alice Adams"},
                {"id": BOT_USER_ID, "email": BOT_EMAIL, "full_name": BOT_FULL_NAME}
            ],
            "subject": "",
            "content": body,
            "type": "private",
            "timestamp": 1_700_000_100,
        }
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

/// Workspace lookup that returns a fixed list — tests inject this so
/// the picker has known choices regardless of any other state.
struct FixedWorkspaceList {
    choices: Vec<WorkspaceChoice>,
}

impl WorkspaceListLookup for FixedWorkspaceList {
    fn list_workspaces<'a>(
        &'a self,
        _ah_user_id: &'a str,
        _channel_type: &'a str,
        _platform_user_id: &'a str,
    ) -> Pin<
        Box<
            dyn std::future::Future<Output = Result<Vec<WorkspaceChoice>, anyhow::Error>>
                + Send
                + 'a,
        >,
    > {
        let choices = self.choices.clone();
        Box::pin(async move { Ok(choices) })
    }
}

// ---------------------------------------------------------------------------
// 1. zulip_install_validates_api_key
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn zulip_install_validates_api_key() {
    let _ = tracing_subscriber::fmt::try_init();

    // Wiremock stand-in for the Zulip realm.  Happy path: any GET to
    // `/api/v1/users/me` returns the bot's identity.  Bad path: a
    // separate mock server returns 401 with `result: "error"`.
    let realm = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/users/me"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "result": "success",
            "msg": "",
            "user_id": BOT_USER_ID,
            "full_name": BOT_FULL_NAME,
            "email": BOT_EMAIL,
            "is_bot": true,
        })))
        .mount(&realm)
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
    // targeting RealZulipApiClient.
    let api_client = Arc::new(RealZulipApiClient::new().with_base_url(realm.uri()));
    state.zulip_api_per_row = Some(Arc::new(SingleZulipClientResolver {
        client: api_client.clone(),
    }));

    let server = Server::with_state(config, state.clone()).await.expect("server");
    let bound = server.bind().await.expect("bind");
    let addr = bound.local_addr();
    let serve = tokio::spawn(async move {
        let _ = bound.serve().await;
    });

    let http = reqwest::Client::new();
    let url = format!("http://{addr}/api/v1/chat/zulip/install");

    // Happy path: valid creds → 200 + row inserted.
    let body = serde_json::json!({
        "tenant_id": DEFAULT_TENANT_ID,
        "base_url": realm.uri(),
        "bot_email": BOT_EMAIL,
        "bot_api_key": BOT_API_KEY,
        "stream_for_dm_picker": null,
        "webhook_secret_override": WEBHOOK_SECRET,
        "bot_full_name": BOT_FULL_NAME,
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
        webhook_url.contains(WEBHOOK_SECRET),
        "webhook URL carries the per-install secret; got {webhook_url}"
    );

    let rows = state
        .chat_org_installs
        .list_active_for_tenant(ZULIP_CHANNEL_TYPE, DEFAULT_TENANT_ID)
        .await
        .expect("list installs");
    assert_eq!(rows.len(), 1, "exactly one install row inserted");
    let row = &rows[0];
    assert_eq!(row.platform_org_id, realm.uri());
    assert_eq!(row.platform_base_url.as_deref(), Some(realm.uri().as_str()));
    let metadata = row.metadata_json();
    assert_eq!(
        metadata.get("bot_email").and_then(|v| v.as_str()),
        Some(BOT_EMAIL),
        "bot_email persisted"
    );
    assert_eq!(
        metadata.get("bot_user_id").and_then(|v| v.as_u64()),
        Some(BOT_USER_ID),
        "validation populated bot_user_id from `users/me` response"
    );
    let enc_b64 = metadata
        .get("bot_api_key_enc_ciphertext")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    assert!(
        !enc_b64.is_empty() && !enc_b64.contains(BOT_API_KEY),
        "encrypted bot_api_key must not contain plaintext"
    );

    // Bad-credentials path: stand up a separate wiremock that returns
    // 401 + `result: "error"` on `/api/v1/users/me`.
    let bad_realm = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/users/me"))
        .respond_with(ResponseTemplate::new(401).set_body_json(serde_json::json!({
            "result": "error",
            "msg": "Invalid API key",
            "code": "INVALID_API_KEY",
        })))
        .mount(&bad_realm)
        .await;

    let mut state2 = state.clone();
    let bad_client = Arc::new(RealZulipApiClient::new().with_base_url(bad_realm.uri()));
    state2.zulip_api_per_row = Some(Arc::new(SingleZulipClientResolver {
        client: bad_client.clone(),
    }));
    let bad_config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        database_path: fresh_db_path(),
        ..ServerConfig::default()
    };
    let bad_server =
        Server::with_state(bad_config.clone(), state2.clone()).await.expect("bad server");
    let bad_bound = bad_server.bind().await.expect("bad bind");
    let bad_addr = bad_bound.local_addr();
    let bad_serve = tokio::spawn(async move {
        let _ = bad_bound.serve().await;
    });

    let bad_body = serde_json::json!({
        "tenant_id": DEFAULT_TENANT_ID,
        "base_url": bad_realm.uri(),
        "bot_email": BOT_EMAIL,
        "bot_api_key": "WRONG-KEY",
    });
    let resp = http
        .post(format!("http://{bad_addr}/api/v1/chat/zulip/install"))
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
        bad_text.contains("Zulip API key validation failed"),
        "diagnostic must point at the API-key failure; got {bad_text}"
    );

    let rows_after_bad = state2
        .chat_org_installs
        .list_active_for_tenant(ZULIP_CHANNEL_TYPE, DEFAULT_TENANT_ID)
        .await
        .expect("list after bad");
    assert_eq!(
        rows_after_bad.len(),
        1,
        "bad credentials must not insert a row"
    );

    serve.abort();
    bad_serve.abort();
}

// ---------------------------------------------------------------------------
// 2. zulip_user_bind_via_dm_token
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn zulip_user_bind_via_dm_token() {
    let _ = tracing_subscriber::fmt::try_init();

    let realm = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v1/messages"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "result": "success",
            "msg": "",
            "id": 9001,
        })))
        .mount(&realm)
        .await;

    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        database_path: fresh_db_path(),
        ..ServerConfig::default()
    };
    let mut state =
        DefaultServerDependencies::new(config.clone()).await.expect("deps").into_state();

    seed_zulip_install(
        state.channel_store.as_ref(),
        state.chat_org_installs.as_ref(),
        &realm.uri(),
        false,
    )
    .await;

    let api_client = Arc::new(RealZulipApiClient::new().with_base_url(realm.uri()));
    state.zulip_api_per_row = Some(Arc::new(SingleZulipClientResolver {
        client: api_client.clone(),
    }));

    // Wire the production dispatcher with an inner scripted dispatcher.
    let inner = ScriptedZulipDispatcher::new(REPLY_BODY);
    let inner_dyn: Arc<dyn ah_rest_server::zulip_inbound::ZulipInboundDispatcher> = inner.clone();
    let production = ProductionZulipDispatcher::new(
        state.chat_bindings.clone(),
        state.chat_room_bindings.clone(),
        state.start_token_signer.clone(),
        state.start_token_seen.clone() as Arc<dyn JtiSeenSet>,
        state.chat_picker_state.clone(),
        inner_dyn,
    );
    state.zulip_dispatcher = Some(Arc::new(production));

    let chat_bindings = state.chat_bindings.clone();
    let server = Server::with_state(config, state.clone()).await.expect("server");
    let bound = server.bind().await.expect("bind");
    let addr = bound.local_addr();
    let serve = tokio::spawn(async move {
        let _ = bound.serve().await;
    });

    // Mint a /bind token via POST /chat/start-tokens.
    let http = reqwest::Client::new();
    let resp = http
        .post(format!("http://{addr}/api/v1/chat/start-tokens"))
        .json(&serde_json::json!({"network": "zulip"}))
        .send()
        .await
        .expect("POST start-tokens");
    assert_eq!(
        resp.status().as_u16(),
        200,
        "POST /chat/start-tokens(zulip) returns 200"
    );
    let body: serde_json::Value = resp.json().await.expect("start-tokens json");
    let token = body
        .get("token")
        .and_then(|v| v.as_str())
        .expect("response carries token")
        .to_string();
    let instructions = body
        .get("instructions")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    assert!(
        instructions.iter().any(|s| {
            s.as_str()
                .map(|t| t.contains("/bind") && t.contains(BOT_EMAIL))
                .unwrap_or(false)
        }),
        "instructions must mention the bot email + /bind command; got: {instructions:?}"
    );

    // POST the webhook with a DM body "/bind <token>" from sender_id=100.
    const ALICE_ID: u64 = 100;
    let envelope = dm_envelope(
        12345,
        ALICE_ID,
        "alice@acme.zulipchat.com",
        &format!("/bind {token}"),
    );
    let url = format!("http://{addr}/api/v1/chat/zulip/webhook/{WEBHOOK_SECRET}");
    let resp = http
        .post(&url)
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .body(serde_json::to_vec(&envelope).expect("serialize"))
        .send()
        .await
        .expect("post webhook");
    assert_eq!(resp.status().as_u16(), 200);

    // Wait for the binding row to land keyed by Alice's user id.
    let store = chat_bindings.clone();
    let bound_ok = wait_until(Duration::from_secs(10), || {
        let store = store.clone();
        async move {
            store
                .get_active(ZULIP_CHANNEL_TYPE, &ALICE_ID.to_string())
                .await
                .ok()
                .flatten()
                .map(|b| b.is_active())
                .unwrap_or(false)
        }
    })
    .await;
    assert!(
        bound_ok,
        "expected chat_user_bindings row for sender_id={ALICE_ID}"
    );

    let binding = chat_bindings
        .get_active(ZULIP_CHANNEL_TYPE, &ALICE_ID.to_string())
        .await
        .expect("get_active")
        .expect("binding row");
    assert_eq!(binding.tenant_id, DEFAULT_TENANT_ID);
    assert_eq!(binding.platform_user_id, ALICE_ID.to_string());
    assert_eq!(binding.platform_chat_id, "alice@acme.zulipchat.com");

    // The outbound confirmation DM landed on wiremock as a
    // `type=private` POST to `/api/v1/messages` carrying the bind
    // success prefix in `content` (form-encoded — assert on a
    // substring that survives form encoding intact).
    let recorded_ok = wait_until(Duration::from_secs(10), || {
        let mock = &realm;
        async move {
            let recorded = mock.received_requests().await.unwrap_or_default();
            recorded.iter().any(|r| {
                let body_text = String::from_utf8_lossy(&r.body);
                let form: HashMap<String, String> =
                    url::form_urlencoded::parse(body_text.as_bytes())
                        .into_owned()
                        .collect();
                form.get("type").map(String::as_str) == Some("private")
                    && form
                        .get("content")
                        .map(|c| c.contains(ZULIP_BIND_SUCCESS_PREFIX))
                        .unwrap_or(false)
            })
        }
    })
    .await;
    assert!(
        recorded_ok,
        "expected bind confirmation DM in wiremock recorder"
    );

    serve.abort();
}

// ---------------------------------------------------------------------------
// 3. zulip_stream_flow_a_token_bind
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn zulip_stream_flow_a_token_bind() {
    let _ = tracing_subscriber::fmt::try_init();

    let realm = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v1/messages"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "result": "success",
            "msg": "",
            "id": 9002,
        })))
        .mount(&realm)
        .await;

    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        database_path: fresh_db_path(),
        ..ServerConfig::default()
    };
    let mut state =
        DefaultServerDependencies::new(config.clone()).await.expect("deps").into_state();
    seed_zulip_install(
        state.channel_store.as_ref(),
        state.chat_org_installs.as_ref(),
        &realm.uri(),
        false,
    )
    .await;

    let api_client = Arc::new(RealZulipApiClient::new().with_base_url(realm.uri()));
    state.zulip_api_per_row = Some(Arc::new(SingleZulipClientResolver {
        client: api_client.clone(),
    }));

    // Wire the production dispatcher with an inner scripted dispatcher
    // we can poll for the post-bind agent-invocation step.
    let inner = ScriptedZulipDispatcher::new(REPLY_BODY);
    let production = ProductionZulipDispatcher::new(
        state.chat_bindings.clone(),
        state.chat_room_bindings.clone(),
        state.start_token_signer.clone(),
        state.start_token_seen.clone() as Arc<dyn JtiSeenSet>,
        state.chat_picker_state.clone(),
        inner.clone(),
    );
    state.zulip_dispatcher = Some(Arc::new(production));

    // Mint a project-bind token directly via the signer.
    let workspace_id = "ws-acme-web";
    let now = chrono::Utc::now().timestamp();
    let claims = StartTokenClaims {
        network: "zulip".to_string(),
        tenant_id: DEFAULT_TENANT_ID.to_string(),
        ah_user_id: "ah-user-alice".to_string(),
        scope: CHAT_PROJECT_BIND_SCOPE.to_string(),
        exp: now + 600,
        iat: now,
        jti: ah_bot_manager::fresh_jti(),
        bot_channel_id: None,
        workspace_id: Some(workspace_id.to_string()),
    };
    let token = state.start_token_signer.sign(&claims).expect("sign");

    let chat_room_bindings = state.chat_room_bindings.clone();
    let server = Server::with_state(config, state.clone()).await.expect("server");
    let bound = server.bind().await.expect("bind");
    let addr = bound.local_addr();
    let serve = tokio::spawn(async move {
        let _ = bound.serve().await;
    });

    let http = reqwest::Client::new();

    // POST a stream message: `@**Agent Harbor** /connect <token>` in
    // stream_id=200 / topic=general.
    const STREAM_ID: u64 = 200;
    let stream_name = "engineering";
    let topic = "general";
    const ALICE_ID: u64 = 100;

    let envelope = stream_message_envelope(
        22222,
        STREAM_ID,
        stream_name,
        topic,
        ALICE_ID,
        "alice@acme.zulipchat.com",
        &format!("@**{BOT_FULL_NAME}** /connect {token}"),
    );
    let url = format!("http://{addr}/api/v1/chat/zulip/webhook/{WEBHOOK_SECRET}");
    let resp = http
        .post(&url)
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .body(serde_json::to_vec(&envelope).expect("serialize"))
        .send()
        .await
        .expect("post webhook");
    assert_eq!(resp.status().as_u16(), 200);

    // Wait for the room-binding row.
    let store = chat_room_bindings.clone();
    let bound_ok = wait_until(Duration::from_secs(10), || {
        let store = store.clone();
        async move {
            store
                .get_active(ZULIP_CHANNEL_TYPE, &STREAM_ID.to_string())
                .await
                .ok()
                .flatten()
                .map(|b| b.is_active())
                .unwrap_or(false)
        }
    })
    .await;
    assert!(
        bound_ok,
        "expected chat_room_bindings row for stream_id={STREAM_ID}"
    );

    let binding = chat_room_bindings
        .get_active(ZULIP_CHANNEL_TYPE, &STREAM_ID.to_string())
        .await
        .expect("get_active")
        .expect("binding row");
    assert_eq!(binding.workspace_id, workspace_id);
    assert_eq!(binding.tenant_id, DEFAULT_TENANT_ID);

    // Subsequent message in the same stream (not a command) → routed
    // to inner.  The first message is a /connect command, so inner
    // must not yet have observed it.
    assert!(
        inner.seen().is_empty(),
        "inner dispatcher must NOT receive /connect commands"
    );

    let envelope2 = stream_message_envelope(
        22223,
        STREAM_ID,
        stream_name,
        topic,
        ALICE_ID,
        "alice@acme.zulipchat.com",
        &format!("@**{BOT_FULL_NAME}** help me with this bug"),
    );
    let resp = http
        .post(&url)
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .body(serde_json::to_vec(&envelope2).expect("serialize"))
        .send()
        .await
        .expect("post second");
    assert_eq!(resp.status().as_u16(), 200);

    let inner_clone = inner.clone();
    let saw_inner = wait_until(Duration::from_secs(10), || {
        let i = inner_clone.clone();
        async move { !i.seen().is_empty() }
    })
    .await;
    assert!(
        saw_inner,
        "post-bind stream message must reach the inner dispatcher (it is now bound)"
    );

    serve.abort();
}

// ---------------------------------------------------------------------------
// 4. zulip_stream_flow_b_workspace_picker
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn zulip_stream_flow_b_workspace_picker() {
    let _ = tracing_subscriber::fmt::try_init();

    let realm = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v1/messages"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "result": "success",
            "msg": "",
            "id": 9003,
        })))
        .mount(&realm)
        .await;

    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        database_path: fresh_db_path(),
        ..ServerConfig::default()
    };
    let mut state =
        DefaultServerDependencies::new(config.clone()).await.expect("deps").into_state();
    seed_zulip_install(
        state.channel_store.as_ref(),
        state.chat_org_installs.as_ref(),
        &realm.uri(),
        false,
    )
    .await;

    const ALICE_ID: u64 = 100;
    const STREAM_ID: u64 = 300;

    // Pre-bind alice's Zulip user id to ah-user-alice so the
    // dispatcher recognizes her on bare /connect.
    let ah_user_alice = "ah-user-alice";
    state
        .chat_bindings
        .upsert(
            ZULIP_CHANNEL_TYPE,
            &ALICE_ID.to_string(),
            "alice@acme.zulipchat.com",
            DEFAULT_TENANT_ID,
            ah_user_alice,
        )
        .await
        .expect("pre-bind alice");

    let api_client = Arc::new(RealZulipApiClient::new().with_base_url(realm.uri()));
    state.zulip_api_per_row = Some(Arc::new(SingleZulipClientResolver {
        client: api_client.clone(),
    }));

    let choices = vec![
        WorkspaceChoice {
            tenant_id: DEFAULT_TENANT_ID.to_string(),
            workspace_id: "ws-acme-web".to_string(),
            display_name: "acme/web".to_string(),
        },
        WorkspaceChoice {
            tenant_id: DEFAULT_TENANT_ID.to_string(),
            workspace_id: "ws-acme-infra".to_string(),
            display_name: "acme/infra".to_string(),
        },
    ];
    let workspace_list: Arc<dyn WorkspaceListLookup> = Arc::new(FixedWorkspaceList {
        choices: choices.clone(),
    });

    let inner = ScriptedZulipDispatcher::new(REPLY_BODY);
    let production = ProductionZulipDispatcher::new(
        state.chat_bindings.clone(),
        state.chat_room_bindings.clone(),
        state.start_token_signer.clone(),
        state.start_token_seen.clone() as Arc<dyn JtiSeenSet>,
        state.chat_picker_state.clone(),
        inner.clone(),
    )
    .with_workspace_list(workspace_list);
    state.zulip_dispatcher = Some(Arc::new(production));

    let chat_room_bindings = state.chat_room_bindings.clone();
    let server = Server::with_state(config, state.clone()).await.expect("server");
    let bound = server.bind().await.expect("bind");
    let addr = bound.local_addr();
    let serve = tokio::spawn(async move {
        let _ = bound.serve().await;
    });

    let http = reqwest::Client::new();
    let url = format!("http://{addr}/api/v1/chat/zulip/webhook/{WEBHOOK_SECRET}");

    // 1. Bare `@**bot** /connect` in stream 300.
    let envelope = stream_message_envelope(
        33330,
        STREAM_ID,
        "engineering",
        "design",
        ALICE_ID,
        "alice@acme.zulipchat.com",
        &format!("@**{BOT_FULL_NAME}** /connect"),
    );
    let resp = http
        .post(&url)
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .body(serde_json::to_vec(&envelope).expect("serialize"))
        .send()
        .await
        .expect("post bare /connect");
    assert_eq!(resp.status().as_u16(), 200);

    // The bot must DM the picker.  Inspect wiremock for a
    // `type=private` POST carrying the picker text (form-decoded so
    // we can match on the human-readable workspace display names).
    let picker_dm_seen = wait_until(Duration::from_secs(10), || {
        let mock = &realm;
        async move {
            let recorded = mock.received_requests().await.unwrap_or_default();
            recorded.iter().any(|r| {
                let body_text = String::from_utf8_lossy(&r.body);
                let form: HashMap<String, String> =
                    url::form_urlencoded::parse(body_text.as_bytes())
                        .into_owned()
                        .collect();
                if form.get("type").map(String::as_str) != Some("private") {
                    return false;
                }
                let content = form.get("content").cloned().unwrap_or_default();
                content.contains("acme/web") && content.contains("acme/infra")
            })
        }
    })
    .await;
    assert!(
        picker_dm_seen,
        "picker DM must mention both workspace display names"
    );

    // 2. Follow-up DM: `/connect 2` from the same sender.
    let envelope = dm_envelope(33331, ALICE_ID, "alice@acme.zulipchat.com", "/connect 2");
    let resp = http
        .post(&url)
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .body(serde_json::to_vec(&envelope).expect("serialize"))
        .send()
        .await
        .expect("post /connect 2");
    assert_eq!(resp.status().as_u16(), 200);

    // Binding lands for workspace 2 (acme/infra) under stream 300.
    let store = chat_room_bindings.clone();
    let bound_ok = wait_until(Duration::from_secs(10), || {
        let store = store.clone();
        async move {
            store
                .get_active(ZULIP_CHANNEL_TYPE, &STREAM_ID.to_string())
                .await
                .ok()
                .flatten()
                .map(|b| b.is_active() && b.workspace_id == "ws-acme-infra")
                .unwrap_or(false)
        }
    })
    .await;
    assert!(
        bound_ok,
        "expected chat_room_bindings row for stream {STREAM_ID} -> workspace 2 (ws-acme-infra)"
    );

    serve.abort();
}

// ---------------------------------------------------------------------------
// 5. zulip_per_topic_override
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn zulip_per_topic_override() {
    let _ = tracing_subscriber::fmt::try_init();

    let realm = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v1/messages"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "result": "success",
            "msg": "",
            "id": 9004,
        })))
        .mount(&realm)
        .await;

    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        database_path: fresh_db_path(),
        ..ServerConfig::default()
    };
    let mut state =
        DefaultServerDependencies::new(config.clone()).await.expect("deps").into_state();
    // allow_per_topic_bindings = true
    seed_zulip_install(
        state.channel_store.as_ref(),
        state.chat_org_installs.as_ref(),
        &realm.uri(),
        true,
    )
    .await;

    const STREAM_ID: u64 = 300;
    const ALICE_ID: u64 = 100;
    let workspace_a = "ws-acme-web";
    let workspace_b = "ws-acme-infra";

    // Bind stream 300 to workspace A at stream level.
    state
        .chat_room_bindings
        .upsert(
            ZULIP_CHANNEL_TYPE,
            &STREAM_ID.to_string(),
            DEFAULT_TENANT_ID,
            workspace_a,
            "ah-user-installer",
        )
        .await
        .expect("seed stream-level binding");

    // Bind stream 300 topic "ops" to workspace B at the topic level.
    let topic_b_key = format!("{STREAM_ID}:ops");
    state
        .chat_room_bindings
        .upsert(
            ZULIP_CHANNEL_TYPE,
            &topic_b_key,
            DEFAULT_TENANT_ID,
            workspace_b,
            "ah-user-installer",
        )
        .await
        .expect("seed topic-level binding");

    // Pre-bind alice so unbound-sender allowlist does not short-circuit.
    state
        .chat_bindings
        .upsert(
            ZULIP_CHANNEL_TYPE,
            &ALICE_ID.to_string(),
            "alice@acme.zulipchat.com",
            DEFAULT_TENANT_ID,
            "ah-user-alice",
        )
        .await
        .expect("pre-bind alice");

    let api_client = Arc::new(RealZulipApiClient::new().with_base_url(realm.uri()));
    state.zulip_api_per_row = Some(Arc::new(SingleZulipClientResolver {
        client: api_client.clone(),
    }));

    let inner = ScriptedZulipDispatcher::new(REPLY_BODY);
    let production = ProductionZulipDispatcher::new(
        state.chat_bindings.clone(),
        state.chat_room_bindings.clone(),
        state.start_token_signer.clone(),
        state.start_token_seen.clone() as Arc<dyn JtiSeenSet>,
        state.chat_picker_state.clone(),
        inner.clone(),
    );
    state.zulip_dispatcher = Some(Arc::new(production));

    let server = Server::with_state(config, state.clone()).await.expect("server");
    let bound = server.bind().await.expect("bind");
    let addr = bound.local_addr();
    let serve = tokio::spawn(async move {
        let _ = bound.serve().await;
    });

    let http = reqwest::Client::new();
    let url = format!("http://{addr}/api/v1/chat/zulip/webhook/{WEBHOOK_SECRET}");

    // 1. Message in stream 300, topic "ops" → must route via workspace B.
    let envelope_ops = stream_message_envelope(
        44440,
        STREAM_ID,
        "engineering",
        "ops",
        ALICE_ID,
        "alice@acme.zulipchat.com",
        &format!("@**{BOT_FULL_NAME}** investigate the alert"),
    );
    let resp = http
        .post(&url)
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .body(serde_json::to_vec(&envelope_ops).expect("serialize"))
        .send()
        .await
        .expect("post ops");
    assert_eq!(resp.status().as_u16(), 200);

    // 2. Message in stream 300, topic "general" → must route via
    //    workspace A (stream-level fallback).
    let envelope_general = stream_message_envelope(
        44441,
        STREAM_ID,
        "engineering",
        "general",
        ALICE_ID,
        "alice@acme.zulipchat.com",
        &format!("@**{BOT_FULL_NAME}** whats new"),
    );
    let resp = http
        .post(&url)
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .body(serde_json::to_vec(&envelope_general).expect("serialize"))
        .send()
        .await
        .expect("post general");
    assert_eq!(resp.status().as_u16(), 200);

    // Verify both messages reached the inner dispatcher with the
    // expected topic + content.
    let saw_both = wait_until(Duration::from_secs(10), || {
        let i = inner.clone();
        async move { i.seen().len() >= 2 }
    })
    .await;
    assert!(saw_both, "both inbound messages must reach the inner dispatcher");

    let seen = inner.seen();
    assert_eq!(seen.len(), 2, "exactly two inbound messages observed");
    let topics: Vec<String> = seen.iter().map(|(_, e)| e.topic.clone()).collect();
    assert!(topics.contains(&"ops".to_string()));
    assert!(topics.contains(&"general".to_string()));

    // Resolve the binding from the dispatcher's lookup path for each
    // (stream, topic) pair — the asymmetry between "ops" and "general"
    // is the central M2 invariant.
    let install = state
        .chat_org_installs
        .list_active_by_channel_type(ZULIP_CHANNEL_TYPE)
        .await
        .expect("list installs");
    let install = install.first().expect("at least one install");
    let binding_ops = ProductionZulipDispatcher::resolve_room_binding(
        state.chat_room_bindings.as_ref(),
        install,
        STREAM_ID,
        "ops",
    )
    .await
    .expect("topic 'ops' must resolve via override");
    assert_eq!(
        binding_ops.workspace_id, workspace_b,
        "ops → workspace B (topic override)"
    );
    let binding_general = ProductionZulipDispatcher::resolve_room_binding(
        state.chat_room_bindings.as_ref(),
        install,
        STREAM_ID,
        "general",
    )
    .await
    .expect("topic 'general' must resolve via stream-level fallback");
    assert_eq!(
        binding_general.workspace_id, workspace_a,
        "general → workspace A (stream-level fallback)"
    );

    // Acknowledge the connect-success constant is exported (silences the
    // unused-import lint when the test happens not to exercise it).
    let _ = ZULIP_CONNECT_SUCCESS_PREFIX;

    serve.abort();
}
