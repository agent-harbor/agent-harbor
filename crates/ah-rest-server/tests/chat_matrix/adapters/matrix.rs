// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Matrix adapter for the cross-network chat matrix harness.
//!
//! Per Matrix-Channel M3 the Flow B scenario joins Telegram + Slack +
//! IRC + Matrix as columns in the cross-network parity matrix.  Unlike
//! the HTTP-webhook adapters (Telegram, Slack) and unlike IRC's
//! persistent TCP connection, Matrix drives inbound through long-poll
//! `/sync` against a real `dendrite` subprocess.
//!
//! The harness brings up its own dendrite fixture per Flow B scenario
//! call so multiple matrix flows can run in the same process without
//! colliding on user accounts or room IDs.  The fixture, alice's
//! access token, the bot's mxid + token, and the bound room ID all
//! live in a [`MatrixFlowBState`] held under a tokio mutex inside the
//! [`MatrixMatrixAdapter`]; `mock_client` on the [`ChatMatrixContext`]
//! aliases the same shared state so per-context helpers can downcast.
//!
//! ## Helpers copied from matrix_m2.rs
//!
//! `seed_matrix_install`, `FixedWorkspaceList`, the production
//! dispatcher wiring, `join_room`, `wait_for_bot_join`,
//! `room_id_pointer` are all copied (verbatim) from `matrix_m2.rs`.
//! The matrix harness keeps its own copy so per-network tests can
//! evolve without rippling here.

#![allow(dead_code)]

use std::collections::HashMap;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use ah_bot_manager::{
    ChannelStore, ChatBindingStore, ChatOrgInstall, ChatOrgInstallStore, ChatRoomBindingStore,
    CreateChannelParams, CreateOrgInstallParams, JtiSeenSet, MATRIX_CHANNEL_TYPE, MatrixApiClient,
    RealMatrixApiClient,
};
use ah_local_db::{DEFAULT_TENANT_ID, TenantContext};
use ah_rest_server::channel_inbound::{
    PickerState, WorkspaceChoice, WorkspaceListLookup,
};
use ah_rest_server::matrix_inbound::{
    ProductionMatrixDispatcher, ScriptedMatrixDispatcher, SingleMatrixClientResolver,
};

use tokio::sync::Mutex as TokioMutex;

use crate::chat_matrix::{ChatMatrixAdapter, ChatMatrixContext};
use crate::matrix_fixtures::DendriteFixture;

/// Per-instance suffix counter so multiple Flow B scenarios sharing a
/// process don't collide on dendrite user account names.
static SUFFIX_SEED: AtomicU64 = AtomicU64::new(0);

// ---------------------------------------------------------------------------
// Helpers copied (verbatim) from matrix_m2.rs
// ---------------------------------------------------------------------------

fn room_id_pointer(room_id: &str) -> String {
    room_id.replace('~', "~0").replace('/', "~1")
}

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

async fn join_room(
    dendrite: &DendriteFixture,
    token: &str,
    room_id: &str,
) -> anyhow::Result<()> {
    let http = reqwest::Client::builder()
        .timeout(Duration::from_secs(5))
        .build()?;
    let path = format!(
        "/_matrix/client/v3/join/{}",
        urlencoding::encode(room_id),
    );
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

async fn wait_for_bot_join(
    dendrite: &DendriteFixture,
    alice_token: &str,
    bot_mxid: &str,
    room_id: &str,
) -> bool {
    let deadline = std::time::Instant::now() + Duration::from_secs(15);
    let mut since: Option<String> = None;
    while std::time::Instant::now() < deadline {
        let resp = dendrite.sync_once(alice_token, since.as_deref(), 500).await;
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
                    let state_key = ev.get("state_key").and_then(|v| v.as_str()).unwrap_or("");
                    let mem = ev
                        .pointer("/content/membership")
                        .and_then(|v| v.as_str())
                        .unwrap_or("");
                    if ty == "m.room.member" && state_key == bot_mxid && mem == "join" {
                        return true;
                    }
                }
            }
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    false
}

// ---------------------------------------------------------------------------
// Per-adapter state
// ---------------------------------------------------------------------------

/// Shared state stashed in `ChatMatrixContext::mock_client` so helper
/// methods can downcast + reach the dendrite fixture + alice's
/// credentials + the bot's mxid + the bound room.
pub struct MatrixFlowBState {
    pub dendrite: Arc<DendriteFixture>,
    pub bot_mxid: String,
    pub bot_token: String,
    pub alice_mxid: String,
    pub alice_token: String,
    pub bob_mxid: String,
    pub bob_token: String,
    /// The multi-user room alice creates + invites the bot to in
    /// `setup_install_for_flow_b`.  Bare `/connect` is sent here.
    pub room_id: String,
    /// Buffered outbound bodies the bot has sent (read on demand from
    /// alice's /sync stream and accumulated).
    pub buffered_bodies: TokioMutex<Vec<String>>,
    /// Alice's last observed since-token.  Stored so successive
    /// `read_outbound_bodies` calls observe only NEW events instead of
    /// replaying the entire room timeline.
    pub since: TokioMutex<Option<String>>,
    /// Picker DM room the bot creates on bare `/connect`.  Discovered
    /// inside `push_bare_connect` so `push_picker_selection` can DM
    /// `/connect <N>` back into the same room.
    pub picker_room: TokioMutex<Option<String>>,
}

/// Matrix matrix adapter.  Each `setup_install_for_flow_b` call brings
/// up its own dendrite subprocess (no fixture sharing across
/// scenarios — dendrite cold-start is the same order of magnitude as
/// ergo's, ~3s).
pub struct MatrixMatrixAdapter;

impl MatrixMatrixAdapter {
    pub fn new() -> Self {
        Self
    }
}

#[async_trait::async_trait]
impl ChatMatrixAdapter for MatrixMatrixAdapter {
    fn channel_type(&self) -> &'static str {
        MATRIX_CHANNEL_TYPE
    }

    fn supports_flow_b(&self) -> bool {
        true
    }

    async fn setup_install_with_binding(
        &self,
        state: &mut ah_rest_server::state::AppState,
        workspace_id: &str,
    ) -> ChatMatrixContext {
        let _ = workspace_id;
        // M3 matrix scope only exercises Flow B — see telegram /
        // slack for the binding-already-present scenarios.
        self.setup_install_for_flow_b(state, vec![]).await
    }

    async fn setup_install_for_flow_b(
        &self,
        state: &mut ah_rest_server::state::AppState,
        workspaces: Vec<(String, String)>,
    ) -> ChatMatrixContext {
        let suffix = SUFFIX_SEED.fetch_add(1, Ordering::SeqCst);
        let bot_localpart = format!("ahbot{suffix}");
        let alice_localpart = format!("alice{suffix}");
        let bob_localpart = format!("bob{suffix}");

        // 1. Boot dendrite + register the three users.
        let dendrite = Arc::new(DendriteFixture::start().await);
        let homeserver_url = dendrite.base_url();
        let (bot_mxid, bot_token) = dendrite
            .create_user(&bot_localpart, "botpass1")
            .await
            .expect("register bot");
        let (alice_mxid, alice_token) = dendrite
            .create_user(&alice_localpart, "alicepass1")
            .await
            .expect("register alice");
        let (bob_mxid, bob_token) = dendrite
            .create_user(&bob_localpart, "bobpass1")
            .await
            .expect("register bob");

        // 2. Seed the matrix install.
        seed_matrix_install(
            state.channel_store.as_ref(),
            state.chat_org_installs.as_ref(),
            &homeserver_url,
            &bot_mxid,
            &bot_token,
            &format!("bot-device-{suffix}"),
        )
        .await;

        // 3. Pre-bind alice so the bare `/connect` dispatcher recognises
        //    her (the matrix Flow B scenario asserts the bare `/connect`
        //    picker flow, NOT the `/bind` flow).
        let ah_user_id = format!("ah-user-matrix-{suffix}");
        state
            .chat_bindings
            .upsert(
                MATRIX_CHANNEL_TYPE,
                &alice_mxid,
                &alice_mxid,
                DEFAULT_TENANT_ID,
                &ah_user_id,
            )
            .await
            .expect("pre-bind alice");

        // 4. Wire the production matrix dispatcher with the workspace
        //    list the scenario supplied.  The picker DMs alice.
        let choices: Vec<WorkspaceChoice> = workspaces
            .into_iter()
            .map(|(workspace_id, display_name)| WorkspaceChoice {
                tenant_id: DEFAULT_TENANT_ID.to_string(),
                workspace_id,
                display_name,
            })
            .collect();
        let workspace_list: Arc<dyn WorkspaceListLookup> = Arc::new(FixedWorkspaceList {
            choices,
        });
        let inner_scripted = ScriptedMatrixDispatcher::new("matrix-inner-bound-reply");
        let dispatcher = ProductionMatrixDispatcher::new(
            state.chat_bindings.clone() as Arc<ChatBindingStore>,
            state.chat_room_bindings.clone() as Arc<ChatRoomBindingStore>,
            state.start_token_signer.clone(),
            state.start_token_seen.clone() as Arc<dyn JtiSeenSet>,
            state.chat_picker_state.clone() as PickerState,
            inner_scripted,
        )
        .with_workspace_list(workspace_list);
        state.matrix_dispatcher = Some(Arc::new(dispatcher));
        let client: Arc<dyn MatrixApiClient> = Arc::new(RealMatrixApiClient::new());
        state.matrix_api_per_row =
            Some(Arc::new(SingleMatrixClientResolver { client: client.clone() }));

        // 5. Alice creates a multi-user room (bot + alice + bob).  Bob
        //    joining ensures the room is NOT classified as a DM so the
        //    bare `/connect` picker path fires.
        let room_id = dendrite
            .create_room(&alice_token)
            .await
            .expect("alice creates room");
        dendrite
            .invite_to_room(&room_id, &alice_token, &bot_mxid)
            .await
            .expect("invite bot");
        dendrite
            .invite_to_room(&room_id, &alice_token, &bob_mxid)
            .await
            .expect("invite bob");
        join_room(&dendrite, &bob_token, &room_id)
            .await
            .expect("bob joins room");

        let shared = Arc::new(MatrixFlowBState {
            dendrite: dendrite.clone(),
            bot_mxid: bot_mxid.clone(),
            bot_token,
            alice_mxid: alice_mxid.clone(),
            alice_token,
            bob_mxid,
            bob_token,
            room_id: room_id.clone(),
            buffered_bodies: TokioMutex::new(Vec::new()),
            since: TokioMutex::new(None),
            picker_room: TokioMutex::new(None),
        });

        let mut extras = HashMap::new();
        extras.insert("ah_user_id".to_string(), ah_user_id);
        extras.insert("bot_mxid".to_string(), bot_mxid);
        extras.insert("room_id".to_string(), room_id.clone());

        ChatMatrixContext {
            channel_type: MATRIX_CHANNEL_TYPE.to_string(),
            install_id: format!("matrix-matrix-{suffix}"),
            platform_chat_or_project_id: room_id,
            platform_user_id: alice_mxid,
            mock_client: shared as Arc<dyn std::any::Any + Send + Sync>,
            mock_client_secondary: None,
            signing_secret: String::new(),
            webhook_secret: String::new(),
            workspace_id: String::new(),
            extras,
        }
    }

    async fn push_bare_connect(
        &self,
        _addr: SocketAddr,
        ctx: &ChatMatrixContext,
    ) -> anyhow::Result<()> {
        let shared = downcast_shared(ctx)?;

        // Wait for the bot to auto-join the multi-user room.  Without
        // this gate, `send_message` posts the mention before the bot
        // has joined, and the bot's /sync misses the event.
        let joined = wait_for_bot_join(
            &shared.dendrite,
            &shared.alice_token,
            &shared.bot_mxid,
            &shared.room_id,
        )
        .await;
        if !joined {
            anyhow::bail!("bot did not auto-join room {} within 15s", shared.room_id);
        }

        // Alice posts bare `@bot /connect` in the bound room.
        shared
            .dendrite
            .send_message(
                &shared.room_id,
                &shared.alice_token,
                &format!("{} /connect", shared.bot_mxid),
            )
            .await
            .map_err(|e| anyhow::anyhow!("alice send /connect: {e}"))?;

        // Drain alice's /sync for up to 20s, accepting any DM
        // invitation from the bot + harvesting picker bodies.
        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        self.drain_outbound_into_buffer(&shared, deadline).await;
        Ok(())
    }

    async fn push_picker_selection(
        &self,
        _addr: SocketAddr,
        ctx: &ChatMatrixContext,
        index: usize,
    ) -> anyhow::Result<()> {
        let shared = downcast_shared(ctx)?;
        // Find the picker DM room discovered during `push_bare_connect`.
        let picker_room = shared
            .picker_room
            .lock()
            .await
            .clone()
            .ok_or_else(|| anyhow::anyhow!("picker DM room not yet discovered — call push_bare_connect first"))?;
        shared
            .dendrite
            .send_message(&picker_room, &shared.alice_token, &format!("/connect {index}"))
            .await
            .map_err(|e| anyhow::anyhow!("alice send picker selection: {e}"))?;
        // Drain for up to 10s so the bot's confirmation reply lands.
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        self.drain_outbound_into_buffer(&shared, deadline).await;
        Ok(())
    }

    async fn read_outbound_bodies(&self, ctx: &ChatMatrixContext) -> Vec<String> {
        let Ok(shared) = downcast_shared(ctx) else {
            return Vec::new();
        };
        // Drain anything still in flight before returning the
        // accumulated buffer.  Bounded short deadline so successive
        // matrix-scenario polls converge quickly.
        let deadline = std::time::Instant::now() + Duration::from_millis(250);
        self.drain_outbound_into_buffer(&shared, deadline).await;
        let bodies = shared.buffered_bodies.lock().await.clone();
        bodies
    }
}

impl MatrixMatrixAdapter {
    /// Drain alice's /sync stream up to `deadline`, accepting any DM
    /// invite from the bot + appending every bot-authored message body
    /// to `shared.buffered_bodies`.  When a DM invite is encountered,
    /// alice joins it + records the room id as `shared.picker_room`
    /// so `push_picker_selection` knows where to DM the pick number.
    async fn drain_outbound_into_buffer(
        &self,
        shared: &Arc<MatrixFlowBState>,
        deadline: std::time::Instant,
    ) {
        loop {
            if std::time::Instant::now() >= deadline {
                return;
            }
            let current_since = shared.since.lock().await.clone();
            let resp = match shared
                .dendrite
                .sync_once(&shared.alice_token, current_since.as_deref(), 250)
                .await
            {
                Ok(r) => r,
                Err(_) => {
                    tokio::time::sleep(Duration::from_millis(150)).await;
                    continue;
                }
            };
            if let Some(next) = resp.get("next_batch").and_then(|v| v.as_str()) {
                *shared.since.lock().await = Some(next.to_string());
            }

            // Accept any DM invite from the bot (its picker room).
            let mut newly_joined: Vec<String> = Vec::new();
            if let Some(invite) = resp.pointer("/rooms/invite").and_then(|v| v.as_object()) {
                for invited_room in invite.keys() {
                    if invited_room == &shared.room_id {
                        continue;
                    }
                    if join_room(&shared.dendrite, &shared.alice_token, invited_room)
                        .await
                        .is_ok()
                    {
                        newly_joined.push(invited_room.clone());
                    }
                }
            }
            for jr in &newly_joined {
                *shared.picker_room.lock().await = Some(jr.clone());
            }

            // Harvest every bot-authored body across every joined room
            // (the original multi-user room + the picker DM).
            if let Some(join_obj) = resp.pointer("/rooms/join").and_then(|v| v.as_object()) {
                for (rid, room_obj) in join_obj {
                    let Some(events) =
                        room_obj.pointer("/timeline/events").and_then(|v| v.as_array())
                    else {
                        continue;
                    };
                    for ev in events {
                        let from_bot = ev.get("sender").and_then(|v| v.as_str())
                            == Some(shared.bot_mxid.as_str());
                        if !from_bot {
                            continue;
                        }
                        let body = ev
                            .pointer("/content/body")
                            .and_then(|v| v.as_str())
                            .unwrap_or("");
                        if body.is_empty() {
                            continue;
                        }
                        // Discover the picker room from the FIRST
                        // bot-authored body sent in a non-original
                        // room.
                        if rid != &shared.room_id {
                            let mut guard = shared.picker_room.lock().await;
                            if guard.is_none() {
                                *guard = Some(rid.clone());
                            }
                        }
                        shared.buffered_bodies.lock().await.push(body.to_string());
                    }
                }
            }
            tokio::time::sleep(Duration::from_millis(150)).await;
        }
    }
}

fn downcast_shared(ctx: &ChatMatrixContext) -> anyhow::Result<Arc<MatrixFlowBState>> {
    ctx.mock_client
        .clone()
        .downcast::<MatrixFlowBState>()
        .map_err(|_| anyhow::anyhow!("matrix matrix shared-state downcast failed"))
}
