// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Matrix-Channel M2 integration tests.
//!
//! Five verification entries from `specs/Public/Matrix-Channel.milestones.org`:
//!
//! 1. `matrix_install_validates_login` — POST
//!    `/api/v1/chat/matrix/install` calls `/login` against a real
//!    dendrite subprocess.  Valid creds → 200 + row inserted with the
//!    envelope-encrypted access token.  Invalid → 400 with
//!    `"Matrix login failed"`, no row.
//! 2. `matrix_user_bind_via_dm_token` — Alice creates a DM with the
//!    bot and sends `/bind <token>`.  The dispatcher consumes the
//!    token + inserts `chat_user_bindings` keyed by her full mxid.
//!    The bot replies in the same DM room.
//! 3. `matrix_room_flow_a_token_bind` — Alice INVITEs the bot to a
//!    multi-user room and posts `@bot /connect <project-token>`.
//!    The dispatcher consumes the token + inserts
//!    `chat_room_bindings` with `platform_chat_id=<room_id>`.
//! 4. `matrix_room_flow_b_workspace_picker` — Bound alice posts
//!    `@bot /connect` bare in a multi-user room.  The bot creates a
//!    DM with her and sends a numbered picker.  Alice DMs back
//!    `/connect 2`.  The binding is inserted for workspace 2.
//! 5. `matrix_cross_homeserver_user` — Two users with different
//!    localparts simulating federated mxids.  Each /bind establishes a
//!    distinct binding row keyed by full mxid; the dispatcher's
//!    binding lookup proves cross-homeserver users are first-class.

#![allow(clippy::too_many_lines)]

mod matrix_fixtures;

use std::collections::HashMap;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use ah_bot_manager::{
    CHAT_PROJECT_BIND_SCOPE, ChannelStore, ChatBindingStore, ChatOrgInstall, ChatOrgInstallStore,
    ChatRoomBindingStore, CreateChannelParams, CreateOrgInstallParams, JtiSeenSet,
    MATRIX_CHANNEL_TYPE, MatrixApiClient, RealMatrixApiClient, StartTokenClaims, StartTokenSigner,
};
use ah_local_db::{DEFAULT_TENANT_ID, TenantContext};
use ah_rest_server::Server;
use ah_rest_server::channel_inbound::{
    CHAT_USER_BIND_SCOPE, PickerState, WorkspaceChoice, WorkspaceListLookup,
};
use ah_rest_server::config::ServerConfig;
use ah_rest_server::dependencies::DefaultServerDependencies;
use ah_rest_server::matrix_inbound::{
    MATRIX_BIND_SUCCESS_PREFIX, MATRIX_CONNECT_SUCCESS_PREFIX, ProductionMatrixDispatcher,
    ScriptedMatrixDispatcher, SingleMatrixClientResolver,
};

use matrix_fixtures::{DendriteFixture, FIXTURE_SERVER_NAME, dendrite_http_client};

// ---------------------------------------------------------------------------
// Test isolation helpers
// ---------------------------------------------------------------------------

static DB_COUNTER: AtomicU64 = AtomicU64::new(0);

fn fresh_db_path() -> String {
    let pid = std::process::id();
    let n = DB_COUNTER.fetch_add(1, Ordering::SeqCst);
    let p = std::env::temp_dir().join(format!("ah_matrix_m2_{pid}_{n}.sqlite"));
    let _ = std::fs::remove_file(&p);
    format!("sqlite:{}", p.display())
}

fn room_id_pointer(room_id: &str) -> String {
    room_id.replace('~', "~0").replace('/', "~1")
}

/// Seed a `chat_org_installs` row that points the supervisor at the
/// dendrite fixture using the freshly-minted bot credentials.  Mirrors
/// the M1 helper but takes a tenant_id parameter so the start-token
/// claims line up with the seeded row.
async fn seed_matrix_install(
    channel_store: &dyn ChannelStore,
    install_store: &ChatOrgInstallStore,
    homeserver_url: &str,
    bot_mxid: &str,
    bot_access_token: &str,
    bot_device_id: &str,
) -> ChatOrgInstall {
    let tenant = TenantContext::default();
    let channel = channel_store
        .create(
            &tenant,
            &CreateChannelParams {
                channel_type: MATRIX_CHANNEL_TYPE.to_string(),
                chat_id: None,
                token: Some("placeholder".to_string()),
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

    let install = install_store
        .create(CreateOrgInstallParams {
            channel_id: channel.record.id.clone(),
            channel_type: MATRIX_CHANNEL_TYPE.to_string(),
            platform_org_id: bot_mxid.to_string(),
            platform_base_url: Some(homeserver_url.to_string()),
            access_token_enc: bot_access_token.as_bytes().to_vec(),
            tenant_id: DEFAULT_TENANT_ID.to_string(),
            installed_by_ah_user_id: "installer".to_string(),
            install_metadata: Some(serde_json::json!({
                "bot_mxid": bot_mxid,
                "device_id": bot_device_id,
            })),
            enterprise_id: None,
        })
        .await
        .expect("create chat_org_installs row");
    install
}

/// Workspace lookup returning a fixed list.  Used by Flow B test.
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

/// Poll alice's `/sync` stream until `pred` is true for at least one
/// timeline event in `room_id`, or the deadline elapses.  Returns
/// `(matched_event, last_since_token)`.
async fn wait_for_event_in_room(
    dendrite: &DendriteFixture,
    access_token: &str,
    since: Option<String>,
    room_id: &str,
    deadline: std::time::Instant,
    mut pred: impl FnMut(&serde_json::Value) -> bool,
) -> (Option<serde_json::Value>, Option<String>) {
    let mut current_since = since;
    while std::time::Instant::now() < deadline {
        let resp = match dendrite.sync_once(access_token, current_since.as_deref(), 500).await {
            Ok(r) => r,
            Err(_) => {
                tokio::time::sleep(Duration::from_millis(200)).await;
                continue;
            }
        };
        if let Some(next) = resp.get("next_batch").and_then(|v| v.as_str()) {
            current_since = Some(next.to_string());
        }
        if let Some(events) = resp.pointer(&format!(
            "/rooms/join/{}/timeline/events",
            room_id_pointer(room_id)
        )) {
            if let Some(arr) = events.as_array() {
                for ev in arr {
                    if pred(ev) {
                        return (Some(ev.clone()), current_since);
                    }
                }
            }
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    (None, current_since)
}

/// Scan ALL `rooms.join.*` rooms in the response looking for a timeline
/// event matching `pred`.  Returns `(room_id, event)` and the updated
/// since-token.
async fn wait_for_event_any_room(
    dendrite: &DendriteFixture,
    access_token: &str,
    since: Option<String>,
    deadline: std::time::Instant,
    mut pred: impl FnMut(&str, &serde_json::Value) -> bool,
) -> (Option<(String, serde_json::Value)>, Option<String>) {
    let mut current_since = since;
    while std::time::Instant::now() < deadline {
        let resp = match dendrite.sync_once(access_token, current_since.as_deref(), 500).await {
            Ok(r) => r,
            Err(_) => {
                tokio::time::sleep(Duration::from_millis(200)).await;
                continue;
            }
        };
        if let Some(next) = resp.get("next_batch").and_then(|v| v.as_str()) {
            current_since = Some(next.to_string());
        }
        if let Some(join) = resp.pointer("/rooms/join").and_then(|v| v.as_object()) {
            for (room_id, room_obj) in join {
                let Some(events) = room_obj.pointer("/timeline/events").and_then(|v| v.as_array())
                else {
                    continue;
                };
                for ev in events {
                    if pred(room_id, ev) {
                        return (Some((room_id.clone(), ev.clone())), current_since);
                    }
                }
            }
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    (None, current_since)
}

const BOT_JOIN_WAIT_TIMEOUT: Duration = Duration::from_secs(45);

fn is_join_membership_event(ev: &serde_json::Value, bot_mxid: &str) -> bool {
    let ty = ev.get("type").and_then(|v| v.as_str()).unwrap_or("");
    let state_key = ev.get("state_key").and_then(|v| v.as_str()).unwrap_or("");
    let mem = ev.pointer("/content/membership").and_then(|v| v.as_str()).unwrap_or("");
    ty == "m.room.member" && state_key == bot_mxid && mem == "join"
}

fn state_membership_is_join(state: &serde_json::Value) -> bool {
    state.pointer("/content/membership").and_then(|v| v.as_str()) == Some("join")
}

/// Wait until dendrite reports the bot as a joined member of `room_id`.
/// Used to gate test steps that require the bot's auto-join to have
/// completed.  The helper checks both `/sync` timeline events and the
/// room state endpoint because under full-suite load dendrite can
/// expose the current membership state after the join event has already
/// scrolled out of the incremental sync window.
async fn wait_for_bot_join(
    dendrite: &DendriteFixture,
    alice_token: &str,
    bot_mxid: &str,
    room_id: &str,
) -> Result<(), String> {
    let deadline = std::time::Instant::now() + BOT_JOIN_WAIT_TIMEOUT;
    let mut since: Option<String> = None;
    let mut polls = 0u32;
    let mut last_next_batch: Option<String> = None;
    let mut last_sync_error: Option<String> = None;
    let mut last_state_error: Option<String> = None;
    let mut last_state: Option<serde_json::Value> = None;
    while std::time::Instant::now() < deadline {
        polls += 1;

        match dendrite.sync_once(alice_token, since.as_deref(), 500).await {
            Ok(resp) => {
                if let Some(next) = resp.get("next_batch").and_then(|v| v.as_str()) {
                    let next = next.to_string();
                    last_next_batch = Some(next.clone());
                    since = Some(next);
                }
                if let Some(events) = resp.pointer(&format!(
                    "/rooms/join/{}/timeline/events",
                    room_id_pointer(room_id)
                )) {
                    if let Some(arr) = events.as_array() {
                        for ev in arr {
                            if is_join_membership_event(ev, bot_mxid) {
                                return Ok(());
                            }
                        }
                    }
                }
            }
            Err(err) => {
                last_sync_error = Some(err.to_string());
            }
        }

        match dendrite.room_member_state(alice_token, room_id, bot_mxid).await {
            Ok(Some(state)) => {
                if state_membership_is_join(&state) {
                    return Ok(());
                }
                last_state = Some(state);
            }
            Ok(None) => {
                last_state = Some(serde_json::json!({"membership_state": "not_found"}));
            }
            Err(err) => {
                last_state_error = Some(err.to_string());
            }
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }

    let last_state = last_state
        .as_ref()
        .and_then(|state| serde_json::to_string(state).ok())
        .unwrap_or_else(|| "none".to_string());
    Err(format!(
        "timed out after {:?} waiting for {bot_mxid} to join {room_id}; polls={polls}, last_next_batch={last_next_batch:?}, last_sync_error={last_sync_error:?}, last_state_error={last_state_error:?}, last_state={last_state}",
        BOT_JOIN_WAIT_TIMEOUT
    ))
}

#[test]
fn bot_join_detection_accepts_timeline_member_join() {
    let ev = serde_json::json!({
        "type": "m.room.member",
        "state_key": "@ahbot:test.local",
        "content": { "membership": "join" }
    });

    assert!(is_join_membership_event(&ev, "@ahbot:test.local"));
}

#[test]
fn bot_join_detection_accepts_current_state_member_join() {
    let state = serde_json::json!({
        "content": { "membership": "join" }
    });

    assert!(state_membership_is_join(&state));
}

#[test]
fn bot_join_detection_rejects_invite_membership() {
    let ev = serde_json::json!({
        "type": "m.room.member",
        "state_key": "@ahbot:test.local",
        "content": { "membership": "invite" }
    });
    let state = serde_json::json!({
        "content": { "membership": "invite" }
    });

    assert!(!is_join_membership_event(&ev, "@ahbot:test.local"));
    assert!(!state_membership_is_join(&state));
}

/// Build a server config with a fresh DB path.
fn fresh_config() -> ServerConfig {
    ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        database_path: fresh_db_path(),
        ..ServerConfig::default()
    }
}

// ---------------------------------------------------------------------------
// 1. matrix_install_validates_login
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn matrix_install_validates_login() {
    let _ = tracing_subscriber::fmt::try_init();

    let dendrite = DendriteFixture::start().await;
    let homeserver_url = dendrite.base_url();

    // Pre-register the bot account so /login can succeed.
    let (bot_mxid, _bot_token) =
        dendrite.create_user("ahbot", "secret-password").await.expect("register ahbot");
    assert_eq!(bot_mxid, format!("@ahbot:{FIXTURE_SERVER_NAME}"));

    let config = fresh_config();
    let state = DefaultServerDependencies::new(config.clone()).await.expect("deps").into_state();

    let server = Server::with_state(config, state.clone()).await.expect("server");
    let bound = server.bind().await.expect("bind");
    let addr = bound.local_addr();
    let serve = tokio::spawn(async move {
        let _ = bound.serve().await;
    });

    let base = format!("http://{addr}");
    let http = reqwest::Client::new();

    // 1) Good credentials → 200 + row.
    let good = serde_json::json!({
        "tenant_id": DEFAULT_TENANT_ID,
        "homeserver_url": homeserver_url,
        "bot_localpart": "ahbot",
        "bot_password": "secret-password",
    });
    let resp = http
        .post(format!("{base}/api/v1/chat/matrix/install"))
        .json(&good)
        .send()
        .await
        .expect("send install");
    assert_eq!(resp.status(), 200, "good creds must yield 200");
    let body: serde_json::Value = resp.json().await.expect("install response json");
    let install_id = body["install_id"].as_i64().expect("install_id");
    assert!(install_id > 0, "install_id must be positive");
    assert_eq!(
        body["bot_mxid"],
        serde_json::Value::String(bot_mxid.clone())
    );

    // Row inserted with envelope-encrypted access token in metadata.
    let installs = state
        .chat_org_installs
        .list_active_by_channel_type(MATRIX_CHANNEL_TYPE)
        .await
        .expect("list installs");
    assert_eq!(installs.len(), 1, "expect one install row");
    let metadata = installs[0].metadata_json();
    assert!(
        metadata.get("access_token_enc_ciphertext").is_some(),
        "metadata must carry envelope-encrypted access token ciphertext"
    );
    assert!(
        metadata.get("access_token_enc_nonce").is_some(),
        "metadata must carry envelope-encrypted access token nonce"
    );
    assert_eq!(
        metadata.get("bot_mxid").and_then(|v| v.as_str()),
        Some(bot_mxid.as_str())
    );
    assert!(
        metadata
            .get("device_id")
            .and_then(|v| v.as_str())
            .map(|s| !s.is_empty())
            .unwrap_or(false),
        "metadata must carry device_id from the /login response"
    );

    // 2) Wrong password → 400 + no new row.
    let bad = serde_json::json!({
        "tenant_id": DEFAULT_TENANT_ID,
        "homeserver_url": homeserver_url,
        "bot_localpart": "ahbot",
        "bot_password": "wrong-password",
    });
    let resp = http
        .post(format!("{base}/api/v1/chat/matrix/install"))
        .json(&bad)
        .send()
        .await
        .expect("send install bad");
    assert_eq!(resp.status(), 400, "wrong password must yield 400");
    let body_text = resp.text().await.expect("body text");
    assert!(
        body_text.contains("Matrix login failed"),
        "400 body must mention 'Matrix login failed'; got {body_text}"
    );
    let installs_after = state
        .chat_org_installs
        .list_active_by_channel_type(MATRIX_CHANNEL_TYPE)
        .await
        .expect("list installs after bad");
    assert_eq!(
        installs_after.len(),
        1,
        "no new row may be created on a failed install"
    );

    serve.abort();
}

// ---------------------------------------------------------------------------
// Shared dispatcher wiring for tests 2 / 3 / 4 / 5
// ---------------------------------------------------------------------------

struct DispatcherWiring {
    dispatcher: ProductionMatrixDispatcher,
    #[allow(dead_code)]
    inner_scripted: Arc<ScriptedMatrixDispatcher>,
}

fn build_dispatcher(
    chat_bindings: Arc<ChatBindingStore>,
    chat_room_bindings: Arc<ChatRoomBindingStore>,
    signer: Arc<StartTokenSigner>,
    seen: Arc<dyn JtiSeenSet>,
    picker_state: PickerState,
    inner_reply: &str,
) -> DispatcherWiring {
    let inner_scripted = ScriptedMatrixDispatcher::new(inner_reply);
    let dispatcher = ProductionMatrixDispatcher::new(
        chat_bindings,
        chat_room_bindings,
        signer,
        seen,
        picker_state,
        inner_scripted.clone(),
    );
    DispatcherWiring {
        dispatcher,
        inner_scripted,
    }
}

// ---------------------------------------------------------------------------
// 2. matrix_user_bind_via_dm_token
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn matrix_user_bind_via_dm_token() {
    let _ = tracing_subscriber::fmt::try_init();

    let dendrite = DendriteFixture::start().await;
    let homeserver_url = dendrite.base_url();

    let (bot_mxid, bot_token) =
        dendrite.create_user("ahbot", "botpass1").await.expect("register ahbot");
    let (alice_mxid, alice_token) =
        dendrite.create_user("alice", "alicepass1").await.expect("register alice");

    let config = fresh_config();
    let mut state =
        DefaultServerDependencies::new(config.clone()).await.expect("deps").into_state();
    let install = seed_matrix_install(
        state.channel_store.as_ref(),
        state.chat_org_installs.as_ref(),
        &homeserver_url,
        &bot_mxid,
        &bot_token,
        "bot-device",
    )
    .await;
    let _ = install;

    // Mint a user-bind token directly via the signer.
    let now = chrono::Utc::now().timestamp();
    let claims = StartTokenClaims {
        network: "matrix".to_string(),
        tenant_id: DEFAULT_TENANT_ID.to_string(),
        ah_user_id: "ah-user-alice".to_string(),
        scope: CHAT_USER_BIND_SCOPE.to_string(),
        exp: now + 600,
        iat: now,
        jti: ah_bot_manager::fresh_jti(),
        bot_channel_id: None,
        workspace_id: None,
    };
    let token = state.start_token_signer.sign(&claims).expect("sign");

    // Wire production dispatcher.
    let chat_bindings = state.chat_bindings.clone();
    let wiring = build_dispatcher(
        state.chat_bindings.clone(),
        state.chat_room_bindings.clone(),
        state.start_token_signer.clone(),
        state.start_token_seen.clone() as Arc<dyn JtiSeenSet>,
        state.chat_picker_state.clone(),
        "matrix-inner-bound-reply",
    );
    state.matrix_dispatcher = Some(Arc::new(wiring.dispatcher));
    let client: Arc<dyn MatrixApiClient> = Arc::new(RealMatrixApiClient::new());
    state.matrix_api_per_row = Some(Arc::new(SingleMatrixClientResolver {
        client: client.clone(),
    }));

    let server = Server::with_state(config, state).await.expect("server");
    let bound = server.bind().await.expect("bind");
    let serve = tokio::spawn(async move {
        let _ = bound.serve().await;
    });

    // Alice creates a DM room with the bot.  `is_direct=true` +
    // `invite=[bot]` produces a 2-member room — the dispatcher's
    // `is_dm` detection then implicitly addresses the bot.
    let dm_room = create_dm_room(&dendrite, &alice_token, &bot_mxid)
        .await
        .expect("alice creates DM with bot");
    wait_for_bot_join(&dendrite, &alice_token, &bot_mxid, &dm_room)
        .await
        .unwrap_or_else(|err| panic!("bot joins alice DM before /bind: {err}"));

    // Alice sends `/bind <token>` in the DM.
    dendrite
        .send_message(&dm_room, &alice_token, &format!("/bind {token}"))
        .await
        .expect("alice sends /bind");

    // Wait for the bot's confirmation reply in the DM room.
    let deadline = std::time::Instant::now() + Duration::from_secs(15);
    let (matched, _) =
        wait_for_event_in_room(&dendrite, &alice_token, None, &dm_room, deadline, |ev| {
            let from_bot = ev.get("sender").and_then(|v| v.as_str()) == Some(bot_mxid.as_str());
            let body = ev.pointer("/content/body").and_then(|v| v.as_str()).unwrap_or("");
            from_bot && body.contains(MATRIX_BIND_SUCCESS_PREFIX)
        })
        .await;
    assert!(
        matched.is_some(),
        "bot must DM alice the bind confirmation within 15s"
    );

    // Binding row inserted, keyed by alice's full mxid.
    let binding = chat_bindings
        .get_active(MATRIX_CHANNEL_TYPE, &alice_mxid)
        .await
        .expect("get_active")
        .expect("binding row must exist for alice");
    assert_eq!(binding.tenant_id, DEFAULT_TENANT_ID);
    assert_eq!(binding.ah_user_id, "ah-user-alice");
    assert_eq!(binding.platform_user_id, alice_mxid);

    serve.abort();
}

// ---------------------------------------------------------------------------
// 3. matrix_room_flow_a_token_bind
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn matrix_room_flow_a_token_bind() {
    let _ = tracing_subscriber::fmt::try_init();

    let dendrite = DendriteFixture::start().await;
    let homeserver_url = dendrite.base_url();

    let (bot_mxid, bot_token) =
        dendrite.create_user("ahbot", "botpass1").await.expect("register ahbot");
    let (_alice_mxid, alice_token) =
        dendrite.create_user("alice", "alicepass1").await.expect("register alice");
    let (bob_mxid, bob_token) =
        dendrite.create_user("bob", "bobpass1").await.expect("register bob");

    let config = fresh_config();
    let mut state =
        DefaultServerDependencies::new(config.clone()).await.expect("deps").into_state();
    seed_matrix_install(
        state.channel_store.as_ref(),
        state.chat_org_installs.as_ref(),
        &homeserver_url,
        &bot_mxid,
        &bot_token,
        "bot-device",
    )
    .await;
    let _ = bob_token;

    // Mint a project-bind token.
    let workspace_id = "ws-acme-web";
    let now = chrono::Utc::now().timestamp();
    let claims = StartTokenClaims {
        network: "matrix".to_string(),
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
    let wiring = build_dispatcher(
        state.chat_bindings.clone(),
        state.chat_room_bindings.clone(),
        state.start_token_signer.clone(),
        state.start_token_seen.clone() as Arc<dyn JtiSeenSet>,
        state.chat_picker_state.clone(),
        "matrix-inner-bound-reply",
    );
    state.matrix_dispatcher = Some(Arc::new(wiring.dispatcher));
    let client: Arc<dyn MatrixApiClient> = Arc::new(RealMatrixApiClient::new());
    state.matrix_api_per_row = Some(Arc::new(SingleMatrixClientResolver {
        client: client.clone(),
    }));

    let server = Server::with_state(config, state).await.expect("server");
    let bound = server.bind().await.expect("bind");
    let serve = tokio::spawn(async move {
        let _ = bound.serve().await;
    });

    // Alice creates a multi-user room + invites the bot + bob, then
    // bob joins.  Three joined members → not a DM → mention required.
    let room_id = dendrite.create_room(&alice_token).await.expect("create room");
    dendrite
        .invite_to_room(&room_id, &alice_token, &bot_mxid)
        .await
        .expect("invite bot");
    dendrite
        .invite_to_room(&room_id, &alice_token, &bob_mxid)
        .await
        .expect("invite bob");
    join_room(&dendrite, &bob_token, &room_id).await.expect("bob joins room");
    wait_for_bot_join(&dendrite, &alice_token, &bot_mxid, &room_id)
        .await
        .unwrap_or_else(|err| panic!("bot joins project-bind room before /connect: {err}"));

    // Alice posts `@bot /connect <token>`.
    dendrite
        .send_message(
            &room_id,
            &alice_token,
            &format!("{bot_mxid} /connect {token}"),
        )
        .await
        .expect("alice posts /connect");

    // Wait for the bot's confirmation reply in the same room.
    let deadline = std::time::Instant::now() + Duration::from_secs(15);
    let (matched, _) =
        wait_for_event_in_room(&dendrite, &alice_token, None, &room_id, deadline, |ev| {
            let from_bot = ev.get("sender").and_then(|v| v.as_str()) == Some(bot_mxid.as_str());
            let body = ev.pointer("/content/body").and_then(|v| v.as_str()).unwrap_or("");
            from_bot && body.contains(MATRIX_CONNECT_SUCCESS_PREFIX) && body.contains(workspace_id)
        })
        .await;
    assert!(
        matched.is_some(),
        "bot must post the connect confirmation within 15s"
    );

    let binding = chat_room_bindings
        .get_active(MATRIX_CHANNEL_TYPE, &room_id)
        .await
        .expect("get_active")
        .expect("room binding must exist");
    assert_eq!(binding.workspace_id, workspace_id);
    assert_eq!(binding.tenant_id, DEFAULT_TENANT_ID);
    assert_eq!(binding.platform_chat_id, room_id);

    serve.abort();
}

// ---------------------------------------------------------------------------
// 4. matrix_room_flow_b_workspace_picker
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn matrix_room_flow_b_workspace_picker() {
    let _ = tracing_subscriber::fmt::try_init();

    let dendrite = DendriteFixture::start().await;
    let homeserver_url = dendrite.base_url();

    let (bot_mxid, bot_token) =
        dendrite.create_user("ahbot", "botpass1").await.expect("register ahbot");
    let (alice_mxid, alice_token) =
        dendrite.create_user("alice", "alicepass1").await.expect("register alice");
    let (bob_mxid, bob_token) =
        dendrite.create_user("bob", "bobpass1").await.expect("register bob");

    let config = fresh_config();
    let mut state =
        DefaultServerDependencies::new(config.clone()).await.expect("deps").into_state();
    seed_matrix_install(
        state.channel_store.as_ref(),
        state.chat_org_installs.as_ref(),
        &homeserver_url,
        &bot_mxid,
        &bot_token,
        "bot-device",
    )
    .await;

    // Pre-bind alice's full mxid to ah-user-alice.
    let ah_user_alice = "ah-user-alice";
    state
        .chat_bindings
        .upsert(
            MATRIX_CHANNEL_TYPE,
            &alice_mxid,
            &alice_mxid,
            DEFAULT_TENANT_ID,
            ah_user_alice,
        )
        .await
        .expect("pre-bind alice");

    // Two workspace choices.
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

    let chat_room_bindings = state.chat_room_bindings.clone();
    let wiring = build_dispatcher(
        state.chat_bindings.clone(),
        state.chat_room_bindings.clone(),
        state.start_token_signer.clone(),
        state.start_token_seen.clone() as Arc<dyn JtiSeenSet>,
        state.chat_picker_state.clone(),
        "matrix-inner-bound-reply",
    );
    let dispatcher_with_list = wiring.dispatcher.with_workspace_list(workspace_list);
    state.matrix_dispatcher = Some(Arc::new(dispatcher_with_list));
    let client: Arc<dyn MatrixApiClient> = Arc::new(RealMatrixApiClient::new());
    state.matrix_api_per_row = Some(Arc::new(SingleMatrixClientResolver {
        client: client.clone(),
    }));

    let server = Server::with_state(config, state).await.expect("server");
    let bound = server.bind().await.expect("bind");
    let serve = tokio::spawn(async move {
        let _ = bound.serve().await;
    });

    // Alice creates a multi-user room (bot + alice + bob); bob joins
    // so the room is not detected as a DM.
    let room_id = dendrite.create_room(&alice_token).await.expect("create room");
    dendrite
        .invite_to_room(&room_id, &alice_token, &bot_mxid)
        .await
        .expect("invite bot");
    dendrite
        .invite_to_room(&room_id, &alice_token, &bob_mxid)
        .await
        .expect("invite bob");
    join_room(&dendrite, &bob_token, &room_id).await.expect("bob joins room");
    wait_for_bot_join(&dendrite, &alice_token, &bot_mxid, &room_id)
        .await
        .unwrap_or_else(|err| panic!("bot joins workspace-picker room before /connect: {err}"));

    // Alice posts bare `@bot /connect`.
    dendrite
        .send_message(&room_id, &alice_token, &format!("{bot_mxid} /connect"))
        .await
        .expect("alice posts bare /connect");

    // The bot DMs alice (creates a NEW DM room + sends a picker message).
    // Find the new room the bot invited alice to AND verify the picker
    // content arrives.
    let picker_deadline = std::time::Instant::now() + Duration::from_secs(20);
    let mut picker_room: Option<String> = None;
    let mut current_since: Option<String> = None;
    let mut saw_acme_web = false;
    let mut saw_acme_infra = false;
    while std::time::Instant::now() < picker_deadline {
        let resp = match dendrite.sync_once(&alice_token, current_since.as_deref(), 500).await {
            Ok(r) => r,
            Err(_) => {
                tokio::time::sleep(Duration::from_millis(200)).await;
                continue;
            }
        };
        if let Some(next) = resp.get("next_batch").and_then(|v| v.as_str()) {
            current_since = Some(next.to_string());
        }
        // Auto-accept any invite the bot sent alice (we need to be in
        // the DM room to read the picker message).
        if let Some(invite_obj) = resp.pointer("/rooms/invite").and_then(|v| v.as_object()) {
            for (invited_room, _) in invite_obj {
                if invited_room == &room_id {
                    continue;
                }
                // alice joins it so subsequent /sync calls see its
                // timeline events.
                let _ = join_room(&dendrite, &alice_token, invited_room).await;
            }
        }
        if let Some(join_obj) = resp.pointer("/rooms/join").and_then(|v| v.as_object()) {
            for (rid, room_obj) in join_obj {
                if rid == &room_id {
                    continue;
                }
                let Some(events) = room_obj.pointer("/timeline/events").and_then(|v| v.as_array())
                else {
                    continue;
                };
                for ev in events {
                    let from_bot =
                        ev.get("sender").and_then(|v| v.as_str()) == Some(bot_mxid.as_str());
                    if !from_bot {
                        continue;
                    }
                    let body = ev.pointer("/content/body").and_then(|v| v.as_str()).unwrap_or("");
                    if body.contains("acme/web") {
                        saw_acme_web = true;
                        picker_room = Some(rid.clone());
                    }
                    if body.contains("acme/infra") {
                        saw_acme_infra = true;
                        picker_room = Some(rid.clone());
                    }
                }
            }
        }
        if saw_acme_web && saw_acme_infra && picker_room.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    assert!(
        saw_acme_web && saw_acme_infra && picker_room.is_some(),
        "bot must DM alice a picker that lists both workspaces; saw acme/web={saw_acme_web}, acme/infra={saw_acme_infra}, room={picker_room:?}"
    );
    let picker_room_id = picker_room.unwrap();

    // Alice sends `/connect 2` in the picker DM room.
    dendrite
        .send_message(&picker_room_id, &alice_token, "/connect 2")
        .await
        .expect("alice picks workspace 2");

    // Wait for the bot's bind confirmation either in the picker DM OR
    // the original room (the dispatcher replies in the same room the
    // command was sent in — the DM).
    let bind_deadline = std::time::Instant::now() + Duration::from_secs(15);
    let (matched, _) = wait_for_event_any_room(
        &dendrite,
        &alice_token,
        current_since.clone(),
        bind_deadline,
        |_rid, ev| {
            let from_bot = ev.get("sender").and_then(|v| v.as_str()) == Some(bot_mxid.as_str());
            let body = ev.pointer("/content/body").and_then(|v| v.as_str()).unwrap_or("");
            from_bot
                && body.contains(MATRIX_CONNECT_SUCCESS_PREFIX)
                && body.contains("ws-acme-infra")
        },
    )
    .await;
    assert!(
        matched.is_some(),
        "bot must post the bind confirmation for workspace 2 (ws-acme-infra)"
    );

    // Room binding row inserted for the ORIGINAL room (the picker was
    // keyed by it).
    let binding = chat_room_bindings
        .get_active(MATRIX_CHANNEL_TYPE, &room_id)
        .await
        .expect("get_active")
        .expect("room binding must exist for the original room");
    assert_eq!(binding.workspace_id, "ws-acme-infra");
    assert_eq!(binding.platform_chat_id, room_id);

    serve.abort();
}

// ---------------------------------------------------------------------------
// 5. matrix_cross_homeserver_user
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn matrix_cross_homeserver_user() {
    let _ = tracing_subscriber::fmt::try_init();

    let dendrite = DendriteFixture::start().await;
    let homeserver_url = dendrite.base_url();

    let (bot_mxid, bot_token) =
        dendrite.create_user("ahbot", "botpass1").await.expect("register ahbot");
    // Two distinct localparts simulating two federated users.  The
    // dispatcher keys bindings on the FULL mxid, so these two are
    // distinct identities even though they share the test homeserver.
    let (alice_mxid, alice_token) =
        dendrite.create_user("alice", "alicepass1").await.expect("register alice");
    let (bob_mxid, bob_token) = dendrite
        .create_user("bob-other-server", "bobpass1")
        .await
        .expect("register bob-other-server");

    assert_eq!(alice_mxid, format!("@alice:{FIXTURE_SERVER_NAME}"));
    assert_eq!(bob_mxid, format!("@bob-other-server:{FIXTURE_SERVER_NAME}"));

    let config = fresh_config();
    let mut state =
        DefaultServerDependencies::new(config.clone()).await.expect("deps").into_state();
    seed_matrix_install(
        state.channel_store.as_ref(),
        state.chat_org_installs.as_ref(),
        &homeserver_url,
        &bot_mxid,
        &bot_token,
        "bot-device",
    )
    .await;

    // Mint two separate user-bind tokens, one per user.
    let now = chrono::Utc::now().timestamp();
    let alice_claims = StartTokenClaims {
        network: "matrix".to_string(),
        tenant_id: DEFAULT_TENANT_ID.to_string(),
        ah_user_id: "ah-user-alice".to_string(),
        scope: CHAT_USER_BIND_SCOPE.to_string(),
        exp: now + 600,
        iat: now,
        jti: ah_bot_manager::fresh_jti(),
        bot_channel_id: None,
        workspace_id: None,
    };
    let bob_claims = StartTokenClaims {
        network: "matrix".to_string(),
        tenant_id: DEFAULT_TENANT_ID.to_string(),
        ah_user_id: "ah-user-bob".to_string(),
        scope: CHAT_USER_BIND_SCOPE.to_string(),
        exp: now + 600,
        iat: now,
        jti: ah_bot_manager::fresh_jti(),
        bot_channel_id: None,
        workspace_id: None,
    };
    let alice_token_jwt = state.start_token_signer.sign(&alice_claims).expect("sign alice");
    let bob_token_jwt = state.start_token_signer.sign(&bob_claims).expect("sign bob");

    let chat_bindings = state.chat_bindings.clone();
    let wiring = build_dispatcher(
        state.chat_bindings.clone(),
        state.chat_room_bindings.clone(),
        state.start_token_signer.clone(),
        state.start_token_seen.clone() as Arc<dyn JtiSeenSet>,
        state.chat_picker_state.clone(),
        "matrix-inner-bound-reply",
    );
    state.matrix_dispatcher = Some(Arc::new(wiring.dispatcher));
    let client: Arc<dyn MatrixApiClient> = Arc::new(RealMatrixApiClient::new());
    state.matrix_api_per_row = Some(Arc::new(SingleMatrixClientResolver {
        client: client.clone(),
    }));

    let server = Server::with_state(config, state).await.expect("server");
    let bound = server.bind().await.expect("bind");
    let serve = tokio::spawn(async move {
        let _ = bound.serve().await;
    });

    // Alice binds via DM.
    let alice_dm = create_dm_room(&dendrite, &alice_token, &bot_mxid)
        .await
        .expect("alice creates DM");
    wait_for_bot_join(&dendrite, &alice_token, &bot_mxid, &alice_dm)
        .await
        .unwrap_or_else(|err| panic!("bot joins alice cross-homeserver DM: {err}"));
    dendrite
        .send_message(&alice_dm, &alice_token, &format!("/bind {alice_token_jwt}"))
        .await
        .expect("alice /bind");

    let alice_deadline = std::time::Instant::now() + Duration::from_secs(15);
    let (matched, _) = wait_for_event_in_room(
        &dendrite,
        &alice_token,
        None,
        &alice_dm,
        alice_deadline,
        |ev| {
            let from_bot = ev.get("sender").and_then(|v| v.as_str()) == Some(bot_mxid.as_str());
            let body = ev.pointer("/content/body").and_then(|v| v.as_str()).unwrap_or("");
            from_bot && body.contains(MATRIX_BIND_SUCCESS_PREFIX)
        },
    )
    .await;
    assert!(matched.is_some(), "alice's bind confirmation must arrive");

    // Bob binds via DM.
    let bob_dm = create_dm_room(&dendrite, &bob_token, &bot_mxid).await.expect("bob creates DM");
    wait_for_bot_join(&dendrite, &bob_token, &bot_mxid, &bob_dm)
        .await
        .unwrap_or_else(|err| panic!("bot joins bob cross-homeserver DM: {err}"));
    dendrite
        .send_message(&bob_dm, &bob_token, &format!("/bind {bob_token_jwt}"))
        .await
        .expect("bob /bind");

    let bob_deadline = std::time::Instant::now() + Duration::from_secs(15);
    let (matched, _) =
        wait_for_event_in_room(&dendrite, &bob_token, None, &bob_dm, bob_deadline, |ev| {
            let from_bot = ev.get("sender").and_then(|v| v.as_str()) == Some(bot_mxid.as_str());
            let body = ev.pointer("/content/body").and_then(|v| v.as_str()).unwrap_or("");
            from_bot && body.contains(MATRIX_BIND_SUCCESS_PREFIX)
        })
        .await;
    assert!(matched.is_some(), "bob's bind confirmation must arrive");

    // Two DISTINCT binding rows keyed by full mxid.
    let alice_binding = chat_bindings
        .get_active(MATRIX_CHANNEL_TYPE, &alice_mxid)
        .await
        .expect("get alice binding")
        .expect("alice binding must exist");
    assert_eq!(alice_binding.platform_user_id, alice_mxid);
    assert_eq!(alice_binding.ah_user_id, "ah-user-alice");

    let bob_binding = chat_bindings
        .get_active(MATRIX_CHANNEL_TYPE, &bob_mxid)
        .await
        .expect("get bob binding")
        .expect("bob binding must exist");
    assert_eq!(bob_binding.platform_user_id, bob_mxid);
    assert_eq!(bob_binding.ah_user_id, "ah-user-bob");

    // Critically: the localparts ("alice", "bob-other-server") differ
    // AND the full mxids differ; the binding lookup uses the full
    // mxid (not the localpart) — that's what proves the abstraction
    // supports federation.
    assert_ne!(
        alice_binding.platform_user_id, bob_binding.platform_user_id,
        "two distinct mxids must yield two distinct platform_user_ids"
    );

    serve.abort();
}

// ---------------------------------------------------------------------------
// Test helpers: createRoom with is_direct + join_room (used by Flow B)
// ---------------------------------------------------------------------------

async fn create_dm_room(
    dendrite: &DendriteFixture,
    creator_token: &str,
    invite_mxid: &str,
) -> anyhow::Result<String> {
    let http = dendrite_http_client();
    let body = serde_json::json!({
        "preset": "trusted_private_chat",
        "is_direct": true,
        "invite": [invite_mxid],
    });
    let resp = http
        .post(format!(
            "{}/_matrix/client/v3/createRoom",
            dendrite.base_url()
        ))
        .bearer_auth(creator_token)
        .json(&body)
        .send()
        .await?;
    let status = resp.status();
    let value: serde_json::Value = resp.json().await?;
    if !status.is_success() {
        anyhow::bail!("createRoom DM failed ({status}): {value}");
    }
    let room_id = value
        .get("room_id")
        .and_then(|v| v.as_str())
        .ok_or_else(|| anyhow::anyhow!("missing room_id: {value}"))?
        .to_string();
    Ok(room_id)
}

async fn join_room(dendrite: &DendriteFixture, token: &str, room_id: &str) -> anyhow::Result<()> {
    let http = dendrite_http_client();
    let path = format!("/_matrix/client/v3/join/{}", urlencoding::encode(room_id),);
    let resp = http
        .post(format!("{}{}", dendrite.base_url(), path))
        .bearer_auth(token)
        .json(&serde_json::json!({}))
        .send()
        .await?;
    let status = resp.status();
    if !status.is_success() {
        let text = resp.text().await.unwrap_or_default();
        anyhow::bail!("join failed ({status}): {text}");
    }
    Ok(())
}
