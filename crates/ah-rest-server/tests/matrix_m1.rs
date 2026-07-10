// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Matrix-Channel M1 integration tests.
//!
//! Three verification entries from the spec land here:
//!
//! - `matrix_m1_dendrite_inbound_to_outbound` — boot AH against a real
//!   `dendrite` subprocess; seed a `chat_org_installs` row pointing at
//!   the dendrite homeserver with the bot's access token; the AH
//!   server's `MatrixSyncSupervisor` long-polls /sync; alice (a SECOND
//!   raw HTTP client) creates a room, invites the bot, the bot
//!   auto-joins, alice sends `@ahbot:test.local hello`; the scripted
//!   dispatcher records one inbound; the bot's reply lands in alice's
//!   /sync stream.
//! - `matrix_m1_room_membership_invite_accept` — as above but the test
//!   focuses on the auto-join path: invite the bot to a fresh room
//!   AFTER the worker is already running; observe that the bot joins
//!   within ~5 s without manual intervention.
//! - `matrix_m1_since_token_persisted` — after processing several
//!   events, the worker's since-token is persisted to
//!   `install_metadata.matrix_since_token`; simulate a worker restart
//!   (stop + start) and confirm the next sync uses the stored token.

#![allow(clippy::too_many_lines)]

mod matrix_fixtures;

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use ah_bot_manager::{
    ChannelStore, ChatOrgInstall, ChatOrgInstallStore, CreateChannelParams, CreateOrgInstallParams,
    MATRIX_CHANNEL_TYPE, MatrixApiClient, RealMatrixApiClient,
};
use ah_local_db::{DEFAULT_TENANT_ID, TenantContext};
use ah_rest_server::Server;
use ah_rest_server::config::ServerConfig;
use ah_rest_server::dependencies::DefaultServerDependencies;
use ah_rest_server::matrix_inbound::{
    MATRIX_SINCE_TOKEN_FIELD, MatrixApiClientResolver, MatrixSyncSupervisor,
    ScriptedMatrixDispatcher, SingleMatrixClientResolver,
};

use matrix_fixtures::{DendriteFixture, FIXTURE_SERVER_NAME};

// ---------------------------------------------------------------------------
// Test isolation helpers
// ---------------------------------------------------------------------------

static DB_COUNTER: AtomicU64 = AtomicU64::new(0);

fn fresh_db_path() -> String {
    let pid = std::process::id();
    let n = DB_COUNTER.fetch_add(1, Ordering::SeqCst);
    let p = std::env::temp_dir().join(format!("ah_matrix_m1_{pid}_{n}.sqlite"));
    let _ = std::fs::remove_file(&p);
    format!("sqlite:{}", p.display())
}

// ---------------------------------------------------------------------------
// Install seeding
// ---------------------------------------------------------------------------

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

    let install = install_store
        .create(CreateOrgInstallParams {
            channel_id: channel.record.id.clone(),
            channel_type: MATRIX_CHANNEL_TYPE.to_string(),
            platform_org_id: FIXTURE_SERVER_NAME.to_string(),
            platform_base_url: Some(homeserver_url.to_string()),
            // M1 carries the access token as plaintext UTF-8 bytes —
            // production envelope-encrypts via the per-tenant DEK.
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

// ---------------------------------------------------------------------------
// matrix_m1_dendrite_inbound_to_outbound
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn matrix_m1_dendrite_inbound_to_outbound() {
    let _ = tracing_subscriber::fmt::try_init();

    let dendrite = DendriteFixture::start().await;
    let homeserver_url = dendrite.base_url();

    // Create bot + alice on dendrite via the open-registration endpoint.
    let (bot_mxid, bot_token) =
        dendrite.create_user("ahbot", "botpass1").await.expect("register ahbot");
    let (_alice_mxid, alice_token) =
        dendrite.create_user("alice", "alicepass1").await.expect("register alice");
    assert_eq!(bot_mxid, "@ahbot:test.local");

    // Alice creates a room and invites the bot.  The bot is NOT yet
    // joined — the supervisor's auto-join path is responsible.
    let room_id = dendrite.create_room(&alice_token).await.expect("alice creates room");
    dendrite
        .invite_to_room(&room_id, &alice_token, &bot_mxid)
        .await
        .expect("alice invites bot");

    // Boot the AH REST server with the dispatcher + per-row resolver
    // wired.  The supervisor will spawn one worker that long-polls
    // /sync against dendrite.
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        database_path: fresh_db_path(),
        ..ServerConfig::default()
    };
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

    let dispatcher = ScriptedMatrixDispatcher::new("ack from matrix m1");
    state.matrix_dispatcher = Some(dispatcher.clone());
    let client: Arc<dyn MatrixApiClient> = Arc::new(RealMatrixApiClient::new());
    state.matrix_api_per_row = Some(Arc::new(SingleMatrixClientResolver {
        client: client.clone(),
    }));

    let server = Server::with_state(config, state.clone()).await.expect("server");
    let bound = server.bind().await.expect("bind");
    let serve = tokio::spawn(async move {
        let _ = bound.serve().await;
    });

    // Wait for the supervisor's worker to auto-join.  Poll alice's
    // /sync stream and look for a `join` membership event for the bot
    // in the room.
    let join_deadline = std::time::Instant::now() + Duration::from_secs(10);
    let mut bot_joined = false;
    let mut alice_since: Option<String> = None;
    while std::time::Instant::now() < join_deadline {
        let resp = dendrite
            .sync_once(&alice_token, alice_since.as_deref(), 500)
            .await
            .expect("alice sync");
        if let Some(next) = resp.get("next_batch").and_then(|v| v.as_str()) {
            alice_since = Some(next.to_string());
        }
        // Look for the bot's join state event in the room's timeline.
        if let Some(room) = resp.pointer(&format!(
            "/rooms/join/{}/timeline/events",
            room_id_pointer(&room_id)
        )) {
            if let Some(arr) = room.as_array() {
                for ev in arr {
                    let is_member =
                        ev.get("type").and_then(|v| v.as_str()) == Some("m.room.member");
                    let key = ev.get("state_key").and_then(|v| v.as_str()).unwrap_or("");
                    let mem =
                        ev.pointer("/content/membership").and_then(|v| v.as_str()).unwrap_or("");
                    if is_member && key == bot_mxid && mem == "join" {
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
        "bot must auto-join the invited room within 10s — confirms the supervisor's worker is processing invitations"
    );

    // Now alice mentions the bot in the room.
    dendrite
        .send_message(&room_id, &alice_token, &format!("{bot_mxid} hello there"))
        .await
        .expect("alice sends mention");

    // Wait up to 10s for the dispatcher to record one inbound AND for
    // alice's /sync stream to observe the bot's reply.
    let reply_deadline = std::time::Instant::now() + Duration::from_secs(10);
    let mut bot_reply_seen = false;
    while std::time::Instant::now() < reply_deadline {
        let resp = dendrite
            .sync_once(&alice_token, alice_since.as_deref(), 500)
            .await
            .expect("alice sync waiting for reply");
        if let Some(next) = resp.get("next_batch").and_then(|v| v.as_str()) {
            alice_since = Some(next.to_string());
        }
        if let Some(events) = resp.pointer(&format!(
            "/rooms/join/{}/timeline/events",
            room_id_pointer(&room_id)
        )) {
            if let Some(arr) = events.as_array() {
                for ev in arr {
                    let from_bot =
                        ev.get("sender").and_then(|v| v.as_str()) == Some(bot_mxid.as_str());
                    let body = ev.pointer("/content/body").and_then(|v| v.as_str()).unwrap_or("");
                    if from_bot && body.contains("ack from matrix m1") {
                        bot_reply_seen = true;
                        break;
                    }
                }
            }
        }
        if bot_reply_seen && !dispatcher.seen().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }

    let inbounds = dispatcher.seen();
    assert!(
        !inbounds.is_empty(),
        "scripted dispatcher must record at least one inbound after alice's mention"
    );
    let matched = inbounds.iter().any(|(_, ev)| {
        ev.body.contains("hello there") && ev.sender == "@alice:test.local" && ev.room_id == room_id
    });
    assert!(
        matched,
        "expected an inbound event from alice in the test room containing 'hello there'; got: {inbounds:?}"
    );
    assert!(
        bot_reply_seen,
        "alice's /sync stream must observe the bot's reply within 10s"
    );

    serve.abort();
}

// ---------------------------------------------------------------------------
// matrix_m1_room_membership_invite_accept
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn matrix_m1_room_membership_invite_accept() {
    let _ = tracing_subscriber::fmt::try_init();

    let dendrite = DendriteFixture::start().await;
    let homeserver_url = dendrite.base_url();

    let (bot_mxid, bot_token) =
        dendrite.create_user("ahbot", "botpass1").await.expect("register ahbot");
    let (_alice_mxid, alice_token) =
        dendrite.create_user("alice", "alicepass1").await.expect("register alice");

    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        database_path: fresh_db_path(),
        ..ServerConfig::default()
    };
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

    let dispatcher = ScriptedMatrixDispatcher::new("auto-join ack");
    state.matrix_dispatcher = Some(dispatcher.clone());
    let client: Arc<dyn MatrixApiClient> = Arc::new(RealMatrixApiClient::new());
    state.matrix_api_per_row = Some(Arc::new(SingleMatrixClientResolver {
        client: client.clone(),
    }));

    let server = Server::with_state(config, state.clone()).await.expect("server");
    let bound = server.bind().await.expect("bind");
    let serve = tokio::spawn(async move {
        let _ = bound.serve().await;
    });

    // Let the supervisor's worker establish its initial /sync cursor
    // before alice creates the room.  This confirms the worker is in
    // long-poll mode (not initial-sync mode) when the invite arrives,
    // which is the path the auto-join logic exercises.
    tokio::time::sleep(Duration::from_millis(1500)).await;

    // Alice creates a NEW room and invites the bot.
    let new_room = dendrite.create_room(&alice_token).await.expect("alice creates new room");
    dendrite
        .invite_to_room(&new_room, &alice_token, &bot_mxid)
        .await
        .expect("alice invites bot");

    // Within ~10 s, the bot's auto-join should fire and alice's /sync
    // stream should show the bot's membership state.
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    let mut bot_joined = false;
    let mut alice_since: Option<String> = None;
    while std::time::Instant::now() < deadline {
        let resp = dendrite
            .sync_once(&alice_token, alice_since.as_deref(), 500)
            .await
            .expect("alice sync");
        if let Some(next) = resp.get("next_batch").and_then(|v| v.as_str()) {
            alice_since = Some(next.to_string());
        }
        if let Some(events) = resp.pointer(&format!(
            "/rooms/join/{}/timeline/events",
            room_id_pointer(&new_room)
        )) {
            if let Some(arr) = events.as_array() {
                for ev in arr {
                    let is_member =
                        ev.get("type").and_then(|v| v.as_str()) == Some("m.room.member");
                    let key = ev.get("state_key").and_then(|v| v.as_str()).unwrap_or("");
                    let mem =
                        ev.pointer("/content/membership").and_then(|v| v.as_str()).unwrap_or("");
                    if is_member && key == bot_mxid && mem == "join" {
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
        "supervisor's auto-join task must process the post-startup invite within 10s"
    );
    serve.abort();
}

// ---------------------------------------------------------------------------
// matrix_m1_since_token_persisted
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn matrix_m1_since_token_persisted() {
    let _ = tracing_subscriber::fmt::try_init();

    let dendrite = DendriteFixture::start().await;
    let homeserver_url = dendrite.base_url();

    let (bot_mxid, bot_token) =
        dendrite.create_user("ahbot", "botpass1").await.expect("register ahbot");
    let (_alice_mxid, alice_token) =
        dendrite.create_user("alice", "alicepass1").await.expect("register alice");

    // Pre-create a room and invite the bot BEFORE the supervisor runs;
    // this guarantees the worker has at least one event to process and
    // produces a non-trivial since-token.
    let room_id = dendrite.create_room(&alice_token).await.expect("alice creates room");
    dendrite
        .invite_to_room(&room_id, &alice_token, &bot_mxid)
        .await
        .expect("alice invites bot");

    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        database_path: fresh_db_path(),
        ..ServerConfig::default()
    };
    let deps = DefaultServerDependencies::new(config.clone()).await.expect("deps");
    let mut state = deps.into_state();
    let install = seed_matrix_install(
        state.channel_store.as_ref(),
        state.chat_org_installs.as_ref(),
        &homeserver_url,
        &bot_mxid,
        &bot_token,
        "bot-device",
    )
    .await;

    let dispatcher = ScriptedMatrixDispatcher::new("ack");
    state.matrix_dispatcher = Some(dispatcher.clone());
    let client: Arc<dyn MatrixApiClient> = Arc::new(RealMatrixApiClient::new());
    let resolver: Arc<dyn MatrixApiClientResolver> = Arc::new(SingleMatrixClientResolver {
        client: client.clone(),
    });
    state.matrix_api_per_row = Some(resolver.clone());

    // Manually drive the supervisor so we can stop / restart it
    // without tearing down the REST server.  We don't need the AH HTTP
    // surface at all for this test.
    let install_store = state.chat_org_installs.clone();
    let supervisor =
        MatrixSyncSupervisor::new(resolver.clone(), dispatcher.clone(), install_store.clone());
    supervisor.start_all().await.expect("start_all");

    // Wait until the worker has persisted a since-token.  Poll the
    // install row's `install_metadata.matrix_since_token` field.
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    let mut first_token: Option<String> = None;
    while std::time::Instant::now() < deadline {
        let fresh = install_store
            .get_by_id(install.id)
            .await
            .expect("get_by_id")
            .expect("install present");
        let meta = fresh.metadata_json();
        if let Some(token) = meta.get(MATRIX_SINCE_TOKEN_FIELD).and_then(|v| v.as_str()) {
            if !token.is_empty() {
                first_token = Some(token.to_string());
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    assert!(
        first_token.is_some(),
        "worker must persist since-token to install_metadata.matrix_since_token within 10s"
    );

    // Re-read the token that is actually live right before we stop the worker.
    // A running Matrix sync worker keeps advancing its `/sync` since-token, so
    // the value persisted by the time we stop may be newer than the first one
    // we observed above — comparing the post-stop value against `first_token`
    // races the worker and fails under load even though nothing is wrong. The
    // property under test is that *shutdown itself* neither drops nor corrupts
    // the persisted token, so we compare the post-stop value against the value
    // that was live at stop time.
    let token_at_stop = install_store
        .get_by_id(install.id)
        .await
        .expect("get_by_id at stop")
        .expect("install present")
        .metadata_json()
        .get(MATRIX_SINCE_TOKEN_FIELD)
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    assert!(
        !token_at_stop.is_empty(),
        "worker must have a persisted since-token before it is stopped"
    );

    // Simulate a worker restart: stop the current worker, then start
    // a fresh supervisor.  The fresh worker should resume from the
    // persisted token and the install_metadata token should keep
    // advancing as new events come in.
    supervisor.stop_install(install.id).await;
    assert_eq!(supervisor.worker_count().await, 0);

    // Inspect what the row looks like to confirm the metadata field
    // survived the worker shutdown.
    let mid = install_store
        .get_by_id(install.id)
        .await
        .expect("get_by_id mid")
        .expect("install present");
    let mid_meta = mid.metadata_json();
    let persisted = mid_meta.get(MATRIX_SINCE_TOKEN_FIELD).and_then(|v| v.as_str()).unwrap_or("");
    assert!(
        !persisted.is_empty() && persisted == token_at_stop,
        "after worker stops, the persisted since-token must remain unchanged across shutdown"
    );

    // Restart a fresh supervisor — it picks up the same install with
    // its persisted token.  We don't have a direct "did the worker use
    // the stored token" hook, so we drive a new event through and
    // confirm the dispatcher fires AND the persisted token advances.
    let supervisor2 =
        MatrixSyncSupervisor::new(resolver, dispatcher.clone(), install_store.clone());
    supervisor2.start_all().await.expect("start_all (restart)");

    // Push a fresh message that mentions the bot.
    let prev_seen_count = dispatcher.seen().len();
    let post_restart_event_id = dendrite
        .send_message(
            &room_id,
            &alice_token,
            &format!("{bot_mxid} after-restart ping"),
        )
        .await
        .expect("alice sends after-restart message");

    // Wait for both (a) the persisted token to advance and (b) the dispatcher
    // to see the exact new event. The dispatcher can process the event before
    // this loop starts, so assert by event id rather than by a post-send count
    // delta.
    let deadline2 = std::time::Instant::now() + Duration::from_secs(10);
    let mut advanced = false;
    let mut saw_post_restart = false;
    while std::time::Instant::now() < deadline2 {
        let fresh = install_store
            .get_by_id(install.id)
            .await
            .expect("get_by_id (post-restart)")
            .expect("install present");
        let token = fresh
            .metadata_json()
            .get(MATRIX_SINCE_TOKEN_FIELD)
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        if !token.is_empty() && token != token_at_stop {
            advanced = true;
        }
        let seen = dispatcher.seen();
        if seen.len() > prev_seen_count
            && seen.iter().any(|(_, ev)| ev.event_id == post_restart_event_id)
        {
            saw_post_restart = true;
        }
        if advanced && saw_post_restart {
            break;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }

    assert!(
        advanced,
        "after restart + a fresh message, the persisted since-token must advance from {token_at_stop}"
    );
    assert!(
        saw_post_restart,
        "after restart, the dispatcher must see the post-restart message — proves the worker is reading /sync from the resumed cursor"
    );

    supervisor2.shutdown().await;
}

/// Pointer-escape a room id for use in `serde_json::Value::pointer`
/// queries (slashes inside the id would break the path).  Room ids
/// contain `!`, `:` and may contain `/` after federation — escape per
/// RFC 6901.
fn room_id_pointer(room_id: &str) -> String {
    room_id.replace('~', "~0").replace('/', "~1")
}
