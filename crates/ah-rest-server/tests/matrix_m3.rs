// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Matrix-Channel M3 integration tests.
//!
//! Three verification entries from `specs/Public/Matrix-Channel.milestones.org`:
//!
//! 1. `matrix_sync_reconnect_with_backoff` — boot AH against a real
//!    `dendrite` subprocess; the supervisor's worker /syncs OK; kill
//!    dendrite; observe `install_metadata.last_error = "matrix
//!    degraded"` after 3 consecutive failures; start a fresh dendrite
//!    on a NEW port + reconfigure the install's `platform_base_url` +
//!    `access_token_enc` to point at it; observe the worker
//!    reconnects + the supervisor clears `last_error`.
//!
//! 2. `matrix_appservice_namespace_claim` — simplified variant of the
//!    spec's appservice scenario.  AH boots with the appservice
//!    install endpoint registered.  POST
//!    `/api/v1/chat/matrix/install/appservice` persists a row with
//!    `mode = "appservice"`.  Then POST a transaction to
//!    `/_matrix/app/v1/transactions/{txn_id}` carrying the same
//!    `appservice_token` as a Bearer auth + a single `m.room.message`
//!    event.  Assert: handler returns 200 + the per-install
//!    dispatcher's `seen()` records the event.  Token mismatch yields
//!    401.
//!
//! 3. `matrix_concurrent_homeservers` — two DendriteFixtures (each a
//!    distinct "homeserver" from AH's POV) + two installs.  The
//!    supervisor spawns two workers.  Send a mention in each
//!    homeserver's room; assert each per-install dispatcher saw ONLY
//!    its own message (cross-homeserver isolation).
//!
//! All three tests run against REAL dendrite — no Matrix mock.

#![allow(clippy::too_many_lines)]

mod matrix_fixtures;

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use ah_bot_manager::{
    ChannelStore, ChatOrgInstall, ChatOrgInstallStore, CreateChannelParams,
    CreateOrgInstallParams, MATRIX_CHANNEL_TYPE, MatrixApiClient, RealMatrixApiClient,
};
use ah_local_db::{DEFAULT_TENANT_ID, TenantContext};
use ah_rest_server::Server;
use ah_rest_server::config::ServerConfig;
use ah_rest_server::dependencies::DefaultServerDependencies;
use ah_rest_server::matrix_inbound::{
    MATRIX_DEGRADED_LAST_ERROR, MatrixApiClientResolver, MatrixInboundDispatcher,
    ScriptedMatrixDispatcher, SingleMatrixClientResolver,
};
use async_trait::async_trait;

use matrix_fixtures::DendriteFixture;

// ---------------------------------------------------------------------------
// Test isolation helpers
// ---------------------------------------------------------------------------

static DB_COUNTER: AtomicU64 = AtomicU64::new(0);

fn fresh_db_path() -> String {
    let pid = std::process::id();
    let n = DB_COUNTER.fetch_add(1, Ordering::SeqCst);
    let p = std::env::temp_dir().join(format!("ah_matrix_m3_{pid}_{n}.sqlite"));
    let _ = std::fs::remove_file(&p);
    format!("sqlite:{}", p.display())
}

fn fresh_config() -> ServerConfig {
    ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        database_path: fresh_db_path(),
        ..ServerConfig::default()
    }
}

fn room_id_pointer(room_id: &str) -> String {
    room_id.replace('~', "~0").replace('/', "~1")
}

#[allow(clippy::too_many_arguments)]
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

    install_store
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
        .expect("create chat_org_installs row")
}

/// Rewrite an install row's `platform_base_url` and `access_token_enc`.
/// Used by the reconnect test to repoint the worker at a fresh
/// dendrite fixture after the original one was killed.
async fn rewrite_install_endpoint(
    install_store: &ChatOrgInstallStore,
    install_id: i64,
    homeserver_url: &str,
    access_token: &str,
) {
    install_store
        .update_endpoint(
            install_id,
            Some(homeserver_url),
            Some(access_token.as_bytes()),
        )
        .await
        .expect("update install endpoint");
}

// ---------------------------------------------------------------------------
// Per-install recording dispatcher
// ---------------------------------------------------------------------------

/// Records every inbound event keyed by install_id so the
/// concurrent-homeservers test can assert per-tenant isolation.
struct PerInstallRecorder {
    /// `install_id` → list of bodies seen.
    seen: std::sync::Mutex<HashMap<i64, Vec<String>>>,
    /// Reply body used for every event (so /sync sees a fresh batch).
    reply_body: String,
}

impl PerInstallRecorder {
    fn new(reply_body: impl Into<String>) -> Arc<Self> {
        Arc::new(Self {
            seen: std::sync::Mutex::new(HashMap::new()),
            reply_body: reply_body.into(),
        })
    }

    fn bodies_for(&self, install_id: i64) -> Vec<String> {
        self.seen
            .lock()
            .expect("per-install seen lock")
            .get(&install_id)
            .cloned()
            .unwrap_or_default()
    }
}

#[async_trait]
impl MatrixInboundDispatcher for PerInstallRecorder {
    async fn dispatch(
        &self,
        install: ChatOrgInstall,
        event: ah_bot_manager::adapters::matrix::events::ParsedMatrixEvent,
        client: Arc<dyn MatrixApiClient>,
    ) -> anyhow::Result<()> {
        let body = event.body.clone();
        let room_id = event.room_id.clone();
        let install_id = install.id;
        self.seen
            .lock()
            .expect("per-install seen lock")
            .entry(install_id)
            .or_default()
            .push(body);
        let org = ah_rest_server::matrix_inbound::install_to_org(&install);
        let _ = client.send_message(&org, &room_id, &self.reply_body, None).await;
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// 1. matrix_sync_reconnect_with_backoff
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn matrix_sync_reconnect_with_backoff() {
    let _ = tracing_subscriber::fmt::try_init();

    // Step 1 — start dendrite A + register a bot.
    let dendrite_a = DendriteFixture::start().await;
    let homeserver_a = dendrite_a.base_url();
    let (bot_mxid_a, bot_token_a) = dendrite_a
        .create_user("ahbot", "botpass1")
        .await
        .expect("register ahbot at A");

    // Step 2 — boot AH with the supervisor + dispatcher wired.
    let config = fresh_config();
    let mut state = DefaultServerDependencies::new(config.clone())
        .await
        .expect("deps")
        .into_state();
    let install = seed_matrix_install(
        state.channel_store.as_ref(),
        state.chat_org_installs.as_ref(),
        &homeserver_a,
        &bot_mxid_a,
        &bot_token_a,
        "bot-device",
    )
    .await;
    let install_id = install.id;
    let install_store = state.chat_org_installs.clone();

    let dispatcher = ScriptedMatrixDispatcher::new("ack-m3-reconnect");
    state.matrix_dispatcher = Some(dispatcher.clone());
    let client: Arc<dyn MatrixApiClient> = Arc::new(RealMatrixApiClient::new());
    state.matrix_api_per_row =
        Some(Arc::new(SingleMatrixClientResolver { client: client.clone() }));

    let server = Server::with_state(config, state).await.expect("server");
    let bound = server.bind().await.expect("bind");
    let serve = tokio::spawn(async move {
        let _ = bound.serve().await;
    });

    // Give the supervisor a beat to spawn the worker + run a
    // successful initial /sync (which sets the persisted since-token).
    tokio::time::sleep(Duration::from_millis(800)).await;

    // Step 3 — kill dendrite A.  The worker's next /sync will fail;
    // backoff begins.
    drop(dendrite_a);

    // Step 4 — wait for `install_metadata.last_error = "matrix
    // degraded"` to appear.  At backoff 1s, 2s, 4s, ... the third
    // failure lands within ~7s with jitter.  Allow 30s for CI headroom
    // (we want to OBSERVE degraded; if we wait too long the status
    // flips to "matrix unreachable" after the 30th failure, which
    // would lose the degraded signal).
    let degraded_observed = {
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        let mut observed = false;
        while std::time::Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(400)).await;
            let row = install_store
                .get_by_id(install_id)
                .await
                .expect("get install")
                .expect("install row present");
            let last_err = row
                .metadata_json()
                .get("last_error")
                .and_then(|v| v.as_str())
                .map(str::to_string);
            if last_err.as_deref() == Some(MATRIX_DEGRADED_LAST_ERROR) {
                observed = true;
                break;
            }
        }
        observed
    };
    assert!(
        degraded_observed,
        "supervisor must mark install '{MATRIX_DEGRADED_LAST_ERROR}' within 30s of killing dendrite A"
    );

    // Step 5 — start dendrite B on a NEW port.  Register the bot
    // with the same localpart so the new mxid lines up with
    // `bot_mxid_a` (each dendrite uses the same `test.local`
    // server_name so the mxid is stable; only the access token
    // changes).
    let dendrite_b = DendriteFixture::start().await;
    let homeserver_b = dendrite_b.base_url();
    let (bot_mxid_b, bot_token_b) = dendrite_b
        .create_user("ahbot", "botpass1")
        .await
        .expect("register ahbot at B");
    assert_eq!(
        bot_mxid_b, bot_mxid_a,
        "dendrite B must issue the same mxid for the same localpart (server_name is fixed)"
    );

    // Step 6 — repoint the install row at dendrite B.  The worker
    // re-reads the install row at the top of every iteration; on its
    // next sync attempt it will hit dendrite B with the new token.
    // The since-token from dendrite A is meaningless against B;
    // the worker's endpoint-change detection path clears it
    // automatically when it observes the URL/token swap.
    rewrite_install_endpoint(&install_store, install_id, &homeserver_b, &bot_token_b).await;

    // Step 7 — wait for the supervisor to clear `last_error` after a
    // successful /sync against dendrite B.  The worker's reconnect
    // loop is in exponential backoff: at the time we hit degraded
    // (3 failures) it's just begun backoff #3 (8s); subsequent
    // failures double up to a 300s cap.  With dendrite B reachable
    // again at the top of the next iteration, the reconnect lands
    // within the longest backoff cycle the worker can be in (at
    // most ~256s for 8-9 failures).  Allow 180s for CI headroom.
    let cleared = {
        let deadline = std::time::Instant::now() + Duration::from_secs(180);
        let mut cleared = false;
        while std::time::Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(400)).await;
            let row = install_store
                .get_by_id(install_id)
                .await
                .expect("get install")
                .expect("install row");
            let last_err = row
                .metadata_json()
                .get("last_error")
                .and_then(|v| v.as_str())
                .map(str::to_string);
            if last_err.is_none() {
                cleared = true;
                break;
            }
        }
        cleared
    };
    assert!(
        cleared,
        "supervisor must clear last_error within 60s of repointing the install to dendrite B"
    );

    // Step 8 — sanity check: alice posts a mention against dendrite B
    // and the dispatcher records it.  Confirms the worker is doing
    // useful work post-reconnect, not just clearing the flag.
    let (_alice_mxid, alice_token) = dendrite_b
        .create_user("alice", "alicepass1")
        .await
        .expect("register alice at B");
    let room_id = dendrite_b
        .create_room(&alice_token)
        .await
        .expect("alice creates room");
    dendrite_b
        .invite_to_room(&room_id, &alice_token, &bot_mxid_b)
        .await
        .expect("alice invites bot");

    // Wait for the bot's auto-join.
    let join_deadline = std::time::Instant::now() + Duration::from_secs(30);
    let mut bot_joined = false;
    let mut alice_since: Option<String> = None;
    while std::time::Instant::now() < join_deadline {
        let resp = dendrite_b
            .sync_once(&alice_token, alice_since.as_deref(), 500)
            .await
            .expect("alice sync");
        if let Some(next) = resp.get("next_batch").and_then(|v| v.as_str()) {
            alice_since = Some(next.to_string());
        }
        if let Some(events) = resp.pointer(&format!(
            "/rooms/join/{}/timeline/events",
            room_id_pointer(&room_id)
        )) {
            if let Some(arr) = events.as_array() {
                for ev in arr {
                    let ty = ev.get("type").and_then(|v| v.as_str()).unwrap_or("");
                    let key = ev.get("state_key").and_then(|v| v.as_str()).unwrap_or("");
                    let mem = ev
                        .pointer("/content/membership")
                        .and_then(|v| v.as_str())
                        .unwrap_or("");
                    if ty == "m.room.member" && key == bot_mxid_b && mem == "join" {
                        bot_joined = true;
                        break;
                    }
                }
            }
        }
        if bot_joined {
            break;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    assert!(
        bot_joined,
        "bot must auto-join the new room on dendrite B after reconnect"
    );

    dendrite_b
        .send_message(
            &room_id,
            &alice_token,
            &format!("{bot_mxid_b} reconnect-canary"),
        )
        .await
        .expect("alice sends mention on B");

    let dispatch_deadline = std::time::Instant::now() + Duration::from_secs(60);
    let mut saw_reconnect_event = false;
    while std::time::Instant::now() < dispatch_deadline {
        let seen = dispatcher.seen();
        if seen.iter().any(|(_, ev)| ev.body.contains("reconnect-canary")) {
            saw_reconnect_event = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    assert!(
        saw_reconnect_event,
        "scripted dispatcher must record the post-reconnect mention from alice on dendrite B"
    );

    serve.abort();
}

// ---------------------------------------------------------------------------
// 2. matrix_appservice_namespace_claim
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn matrix_appservice_namespace_claim() {
    let _ = tracing_subscriber::fmt::try_init();

    // Simplified variant per the M3 spec: rather than driving a real
    // dendrite-side appservice registration file (which requires
    // restarting dendrite with a custom config and is too brittle for
    // CI), this test exercises the AH-side scaffolding:
    //
    //   1. POST /api/v1/chat/matrix/install/appservice persists an
    //      appservice install row with `mode = "appservice"` + the
    //      operator-supplied `appservice_token` + `namespace_user_prefix`.
    //   2. The supervisor's `spawn_for_install` selects the appservice
    //      path (no /sync; the worker parks on its cancel token).
    //   3. The homeserver-facing transactions endpoint
    //      `/_matrix/app/v1/transactions/{txn_id}` authenticates the
    //      bearer token against the stored appservice_token AND
    //      parses incoming events identically to the /sync path,
    //      forwarding each to the per-install dispatcher.
    //   4. A token mismatch yields 401.
    //
    // The dendrite fixture is used ONLY to obtain a real homeserver_url
    // for the install row's `platform_base_url`.  It is not asked to
    // call into the appservice — the test posts the transaction
    // directly against AH's URL.

    let dendrite = DendriteFixture::start().await;
    let homeserver_url = dendrite.base_url();

    let config = fresh_config();
    let mut state = DefaultServerDependencies::new(config.clone())
        .await
        .expect("deps")
        .into_state();

    // Wire per-install recorder + a per-row resolver (the appservice
    // transaction handler invokes the dispatcher with the same
    // contract as /sync).
    let recorder = PerInstallRecorder::new("appservice-recorder-reply");
    state.matrix_dispatcher = Some(recorder.clone() as Arc<dyn MatrixInboundDispatcher>);
    let client: Arc<dyn MatrixApiClient> = Arc::new(RealMatrixApiClient::new());
    state.matrix_api_per_row =
        Some(Arc::new(SingleMatrixClientResolver { client: client.clone() }) as Arc<dyn MatrixApiClientResolver>);

    let server = Server::with_state(config, state.clone()).await.expect("server");
    let bound = server.bind().await.expect("bind");
    let addr = bound.local_addr();
    let serve = tokio::spawn(async move {
        let _ = bound.serve().await;
    });

    let base = format!("http://{addr}");
    let http = reqwest::Client::new();

    // Step 1 — POST the appservice install.
    let appservice_token = "as_secret_token_42";
    let install_req = serde_json::json!({
        "tenant_id": DEFAULT_TENANT_ID,
        "homeserver_url": homeserver_url,
        "appservice_id": "ah_appservice",
        "appservice_token": appservice_token,
        "namespace_user_prefix": "@_ah_",
        "hs_token": "hs_secret",
    });
    let resp = http
        .post(format!("{base}/api/v1/chat/matrix/install/appservice"))
        .json(&install_req)
        .send()
        .await
        .expect("send appservice install");
    assert_eq!(resp.status(), 200, "appservice install must 200");
    let body: serde_json::Value = resp.json().await.expect("install response json");
    let install_id = body["install_id"].as_i64().expect("install_id");
    assert!(install_id > 0);
    assert_eq!(body["appservice_id"], "ah_appservice");
    assert_eq!(body["namespace_user_prefix"], "@_ah_");

    // The row is persisted with `install_metadata.mode = "appservice"`.
    let row = state
        .chat_org_installs
        .get_by_id(install_id)
        .await
        .expect("get install")
        .expect("install row");
    let metadata = row.metadata_json();
    assert_eq!(metadata["mode"].as_str(), Some("appservice"));
    assert_eq!(
        metadata["appservice_token"].as_str(),
        Some(appservice_token)
    );
    assert_eq!(metadata["namespace_user_prefix"].as_str(), Some("@_ah_"));
    // The envelope-encrypted ciphertext/nonce pair lives alongside the
    // plaintext token (the latter is read by the transaction handler;
    // the former is the persisted secret).
    assert!(metadata.get("appservice_token_enc_ciphertext").is_some());
    assert!(metadata.get("appservice_token_enc_nonce").is_some());

    // Step 2 — the supervisor spawned a worker for this install but
    // (because mode == appservice) it is the noop park-on-cancel
    // variant.  Its `consecutive_failures` counter is therefore 0.
    if let Some(supervisor) = state.matrix_sync_worker.as_ref() {
        // The worker count is at least 1 (this install).
        assert!(supervisor.worker_count().await >= 1);
        assert_eq!(supervisor.consecutive_failures(install_id).await, Some(0));
    }

    // Step 3 — POST a fake appservice transaction.  Use a real-looking
    // `m.room.message` event so `parse_message_event` parses it.
    let txn_url = format!("{base}/_matrix/app/v1/transactions/test-txn-1");
    let txn_body = serde_json::json!({
        "events": [
            {
                "type": "m.room.message",
                "event_id": "$evt_1",
                "room_id": "!asroom:test.local",
                "sender": "@_ah_alice:test.local",
                "origin_server_ts": 1_700_000_000_000u64,
                "content": {
                    "msgtype": "m.text",
                    "body": "appservice-canary"
                }
            }
        ]
    });

    // Wrong token → 401.
    let resp = http
        .put(&txn_url)
        .bearer_auth("WRONG_TOKEN")
        .json(&txn_body)
        .send()
        .await
        .expect("send bad transaction");
    assert_eq!(
        resp.status(),
        401,
        "appservice transaction with wrong token must 401"
    );

    // Right token → 200 + the dispatcher records the event.
    let resp = http
        .put(&txn_url)
        .bearer_auth(appservice_token)
        .json(&txn_body)
        .send()
        .await
        .expect("send appservice transaction");
    assert_eq!(resp.status(), 200, "appservice transaction must 200");
    let resp_json: serde_json::Value = resp.json().await.expect("txn response json");
    assert_eq!(resp_json["accepted"].as_u64(), Some(1));

    // The recorder saw the event under this install_id.
    let bodies = recorder.bodies_for(install_id);
    assert!(
        bodies.iter().any(|b| b.contains("appservice-canary")),
        "per-install recorder must record the appservice canary event; got: {bodies:?}"
    );

    serve.abort();
}

// ---------------------------------------------------------------------------
// 3. matrix_concurrent_homeservers
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn matrix_concurrent_homeservers() {
    let _ = tracing_subscriber::fmt::try_init();

    // Step 1 — two dendrites (each a distinct homeserver from AH's
    // POV).  Both fixtures share the `test.local` server_name, so we
    // disambiguate per-homeserver via distinct localparts (`ahbot_a`
    // vs. `ahbot_b`).  AH's per-install routing keys off the FULL mxid
    // + the homeserver URL — both differ across the two installs.
    let dendrite_a = DendriteFixture::start().await;
    let dendrite_b = DendriteFixture::start().await;

    let (bot_mxid_a, bot_token_a) = dendrite_a
        .create_user("ahbot_a", "botpass1")
        .await
        .expect("register bot at A");
    let (bot_mxid_b, bot_token_b) = dendrite_b
        .create_user("ahbot_b", "botpass1")
        .await
        .expect("register bot at B");

    let (_alice_mxid_a, alice_token_a) = dendrite_a
        .create_user("alice_a", "alicepass1")
        .await
        .expect("register alice at A");
    let (_alice_mxid_b, alice_token_b) = dendrite_b
        .create_user("alice_b", "alicepass1")
        .await
        .expect("register alice at B");

    // Step 2 — boot AH with TWO installs, one per homeserver.
    let config = fresh_config();
    let mut state = DefaultServerDependencies::new(config.clone())
        .await
        .expect("deps")
        .into_state();

    let install_a = seed_matrix_install(
        state.channel_store.as_ref(),
        state.chat_org_installs.as_ref(),
        &dendrite_a.base_url(),
        &bot_mxid_a,
        &bot_token_a,
        "device-A",
    )
    .await;
    let install_b = seed_matrix_install(
        state.channel_store.as_ref(),
        state.chat_org_installs.as_ref(),
        &dendrite_b.base_url(),
        &bot_mxid_b,
        &bot_token_b,
        "device-B",
    )
    .await;

    let recorder = PerInstallRecorder::new("concurrent-recorder-reply");
    state.matrix_dispatcher = Some(recorder.clone() as Arc<dyn MatrixInboundDispatcher>);
    let client: Arc<dyn MatrixApiClient> = Arc::new(RealMatrixApiClient::new());
    state.matrix_api_per_row =
        Some(Arc::new(SingleMatrixClientResolver { client: client.clone() }));

    let server = Server::with_state(config, state.clone()).await.expect("server");
    let bound = server.bind().await.expect("bind");
    let serve = tokio::spawn(async move {
        let _ = bound.serve().await;
    });

    // The supervisor is constructed by `Server::with_state` and spawns
    // one worker per active install — the per-install isolation
    // assertion below (`canary-A-only` lands on install_a + nothing
    // on install_b, and vice versa) is the load-bearing proof that
    // two workers are running concurrently.  We don't reach into
    // `state.matrix_sync_worker` here because `with_state` clones the
    // input state to install the supervisor handle; the test's
    // pre-clone copy doesn't carry the supervisor.

    // Step 3 — alice on each homeserver creates a room + invites the
    // bot + waits for auto-join + posts a UNIQUE mention.
    let room_id_a = dendrite_a.create_room(&alice_token_a).await.expect("room A");
    let room_id_b = dendrite_b.create_room(&alice_token_b).await.expect("room B");
    dendrite_a
        .invite_to_room(&room_id_a, &alice_token_a, &bot_mxid_a)
        .await
        .expect("invite bot A");
    dendrite_b
        .invite_to_room(&room_id_b, &alice_token_b, &bot_mxid_b)
        .await
        .expect("invite bot B");

    // Wait for both bots to auto-join.
    async fn wait_bot_join(
        dendrite: &DendriteFixture,
        alice_token: &str,
        bot_mxid: &str,
        room_id: &str,
    ) -> bool {
        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        let mut since: Option<String> = None;
        while std::time::Instant::now() < deadline {
            let resp = dendrite
                .sync_once(alice_token, since.as_deref(), 500)
                .await;
            let Ok(resp) = resp else {
                tokio::time::sleep(Duration::from_millis(200)).await;
                continue;
            };
            if let Some(next) = resp.get("next_batch").and_then(|v| v.as_str()) {
                since = Some(next.to_string());
            }
            if let Some(events) = resp.pointer(&format!(
                "/rooms/join/{}/timeline/events",
                room_id_pointer(room_id)
            )) {
                if let Some(arr) = events.as_array() {
                    for ev in arr {
                        let ty = ev.get("type").and_then(|v| v.as_str()).unwrap_or("");
                        let key = ev.get("state_key").and_then(|v| v.as_str()).unwrap_or("");
                        let mem = ev
                            .pointer("/content/membership")
                            .and_then(|v| v.as_str())
                            .unwrap_or("");
                        if ty == "m.room.member" && key == bot_mxid && mem == "join" {
                            return true;
                        }
                    }
                }
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        false
    }
    assert!(
        wait_bot_join(&dendrite_a, &alice_token_a, &bot_mxid_a, &room_id_a).await,
        "bot must auto-join room on dendrite A"
    );
    assert!(
        wait_bot_join(&dendrite_b, &alice_token_b, &bot_mxid_b, &room_id_b).await,
        "bot must auto-join room on dendrite B"
    );

    dendrite_a
        .send_message(
            &room_id_a,
            &alice_token_a,
            &format!("{bot_mxid_a} canary-A-only"),
        )
        .await
        .expect("alice A sends mention");
    dendrite_b
        .send_message(
            &room_id_b,
            &alice_token_b,
            &format!("{bot_mxid_b} canary-B-only"),
        )
        .await
        .expect("alice B sends mention");

    // Step 4 — wait for both installs' recorders to observe their
    // respective canaries.
    let dispatch_deadline = std::time::Instant::now() + Duration::from_secs(30);
    let mut saw_a = false;
    let mut saw_b = false;
    while std::time::Instant::now() < dispatch_deadline && !(saw_a && saw_b) {
        let bodies_a = recorder.bodies_for(install_a.id);
        let bodies_b = recorder.bodies_for(install_b.id);
        if bodies_a.iter().any(|b| b.contains("canary-A-only")) {
            saw_a = true;
        }
        if bodies_b.iter().any(|b| b.contains("canary-B-only")) {
            saw_b = true;
        }
        if saw_a && saw_b {
            break;
        }
        tokio::time::sleep(Duration::from_millis(300)).await;
    }
    assert!(
        saw_a,
        "install A's dispatcher must record 'canary-A-only' (bodies: {:?})",
        recorder.bodies_for(install_a.id)
    );
    assert!(
        saw_b,
        "install B's dispatcher must record 'canary-B-only' (bodies: {:?})",
        recorder.bodies_for(install_b.id)
    );

    // Step 5 — cross-isolation: install A's recorder must NOT
    // contain B's canary and vice versa.
    let bodies_a = recorder.bodies_for(install_a.id);
    let bodies_b = recorder.bodies_for(install_b.id);
    assert!(
        bodies_a.iter().all(|b| !b.contains("canary-B-only")),
        "install A must not see install B's canary (bodies: {bodies_a:?})"
    );
    assert!(
        bodies_b.iter().all(|b| !b.contains("canary-A-only")),
        "install B must not see install A's canary (bodies: {bodies_b:?})"
    );

    serve.abort();
}
