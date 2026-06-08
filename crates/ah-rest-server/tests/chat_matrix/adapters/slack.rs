// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Slack adapter for the cross-network chat matrix harness.
//!
//! Copied helpers from `slack_m3.rs` (and trimmed) — the matrix
//! harness deliberately keeps its own copy so per-network tests can
//! evolve without rippling here.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use ah_bot_manager::adapters::slack::signature::{
    SLACK_SIGNATURE_HEADER, SLACK_TIMESTAMP_HEADER, compute_signature,
};
use ah_bot_manager::{
    ChannelStore, ChatBindingStore, ChatOrgInstallStore, ChatRoomBindingStore, CreateChannelParams,
    CreateOrgInstallParams, JtiSeenSet, MockSlackApiClient,
};
use ah_local_db::{DEFAULT_TENANT_ID, TenantContext};
use ah_rest_server::channel_inbound::{HandlerReply, test_handler::ScriptedHandler};
use ah_rest_server::channel_inbound::{WorkspaceChoice, WorkspaceListLookup};
use ah_rest_server::slack_inbound::{ProductionSlackDispatcher, SingleSlackClientResolver};

use crate::chat_matrix::{ChatMatrixAdapter, ChatMatrixContext};

const SIGNING_SECRET: &str = "test-slack-matrix-signing-secret";
const BOT_USER_ID: &str = "UBOT_MATRIX";

pub struct SlackMatrixAdapter {
    team_seed: AtomicU64,
    ts_seed: AtomicU64,
}

impl SlackMatrixAdapter {
    pub fn new() -> Self {
        Self {
            team_seed: AtomicU64::new(1),
            ts_seed: AtomicU64::new(1_700_000_000),
        }
    }

    fn next_team_id(&self) -> String {
        format!(
            "T_MATRIX_{:04}",
            self.team_seed.fetch_add(1, Ordering::SeqCst)
        )
    }

    fn next_ts(&self) -> String {
        let n = self.ts_seed.fetch_add(1, Ordering::SeqCst);
        format!("{n}.000100")
    }

    /// Shared setup: seed the install + the user's private binding,
    /// install the production dispatcher, optionally inject a Flow B
    /// workspace list.
    async fn setup_common(
        &self,
        state: &mut ah_rest_server::state::AppState,
        flow_b_choices: Option<Vec<WorkspaceChoice>>,
    ) -> ChatMatrixContext {
        let team_id = self.next_team_id();
        // Suffix is built once and used for both the chat ids and the
        // webhook secret so a single fixture round-trips cleanly.
        let suffix = self.team_seed.load(Ordering::SeqCst);
        let webhook_secret = format!("wh-matrix-slack-{suffix}");

        seed_slack_install(
            state.channel_store.as_ref(),
            state.chat_org_installs.as_ref(),
            &webhook_secret,
            &team_id,
        )
        .await;

        let mock = Arc::new(MockSlackApiClient::new());
        state.slack_api_per_row = Some(Arc::new(SingleSlackClientResolver {
            client: mock.clone(),
        }));

        let (handler, _seen_rx) = ScriptedHandler::new(Vec::<Option<HandlerReply>>::new());
        let mut dispatcher = ProductionSlackDispatcher::new(
            state.db.clone(),
            TenantContext::default(),
            state.chat_bindings.clone(),
            state.chat_room_bindings.clone(),
            state.start_token_signer.clone(),
            state.start_token_seen.clone() as Arc<dyn JtiSeenSet>,
            handler,
            state.chat_picker_state.clone(),
        )
        .with_bot_user_id(BOT_USER_ID);

        if let Some(choices) = flow_b_choices {
            dispatcher = dispatcher.with_workspace_list(Arc::new(FixedWorkspaceList { choices }));
        }

        state.slack_dispatcher = Some(Arc::new(dispatcher));

        let channel_id = format!("C_MATRIX_{suffix:04}");
        let platform_user_id = format!("U_MATRIX_{suffix:04}");

        let bindings: Arc<ChatBindingStore> = state.chat_bindings.clone();
        let ah_user_id = format!("ah-user-matrix-slack-{suffix}");
        let dm_channel = format!("D_MATRIX_{suffix:04}");
        bindings
            .upsert(
                "slack",
                &platform_user_id,
                &dm_channel,
                DEFAULT_TENANT_ID,
                &ah_user_id,
            )
            .await
            .expect("seed slack private binding");

        let mut extras = HashMap::new();
        extras.insert("team_id".to_string(), team_id);
        extras.insert("ah_user_id".to_string(), ah_user_id);
        extras.insert("dm_channel".to_string(), dm_channel);

        ChatMatrixContext {
            channel_type: "slack".to_string(),
            install_id: format!("slack-matrix-{suffix}"),
            platform_chat_or_project_id: channel_id,
            platform_user_id,
            mock_client: mock as Arc<dyn std::any::Any + Send + Sync>,
            mock_client_secondary: None,
            signing_secret: SIGNING_SECRET.to_string(),
            webhook_secret,
            workspace_id: String::new(),
            extras,
        }
    }
}

/// Copied from slack_m3.rs — kept distinct to avoid blast-radius on
/// existing tests.
async fn seed_slack_install(
    channel_store: &dyn ChannelStore,
    install_store: &ChatOrgInstallStore,
    webhook_secret: &str,
    team_id: &str,
) {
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
            platform_org_id: team_id.to_string(),
            platform_base_url: None,
            access_token_enc: b"xoxb-test-token".to_vec(),
            tenant_id: DEFAULT_TENANT_ID.to_string(),
            installed_by_ah_user_id: "installer".to_string(),
            install_metadata: Some(serde_json::json!({
                "webhook_secret": webhook_secret,
                "signing_secret": SIGNING_SECRET,
                "bot_user_id": BOT_USER_ID,
            })),
            enterprise_id: None,
        })
        .await
        .expect("create chat_org_installs row");
}

/// Copied from slack_m3.rs — sign a webhook body.
fn sign_for_test(body: &[u8]) -> (String, String) {
    let now = chrono::Utc::now().timestamp();
    let ts = now.to_string();
    let sig = compute_signature(SIGNING_SECRET.as_bytes(), &ts, body);
    (ts, sig)
}

/// Copied from slack_m3.rs — build an event_callback envelope.
fn message_event_envelope(
    team_id: &str,
    channel_id: &str,
    user: &str,
    ts: &str,
    text: &str,
) -> serde_json::Value {
    serde_json::json!({
        "type": "event_callback",
        "team_id": team_id,
        "event": {
            "type": "message",
            "channel": channel_id,
            "channel_type": "channel",
            "user": user,
            "ts": ts,
            "text": text,
        },
        "authorizations": [
            { "team_id": team_id, "user_id": BOT_USER_ID, "is_bot": true }
        ],
        "event_id": format!("Ev_{ts}"),
        "event_time": 1700000000,
    })
}

/// Copied from slack_m3.rs — build an @mention envelope (text-with-id).
fn mention_event_envelope(
    team_id: &str,
    channel_id: &str,
    user: &str,
    ts: &str,
    body: &str,
) -> serde_json::Value {
    let text = format!("<@{BOT_USER_ID}> {body}");
    message_event_envelope(team_id, channel_id, user, ts, &text)
}

/// Workspace list that returns a fixed list — used for Flow B.
struct FixedWorkspaceList {
    choices: Vec<WorkspaceChoice>,
}

impl WorkspaceListLookup for FixedWorkspaceList {
    fn list_workspaces<'a>(
        &'a self,
        _ah_user_id: &'a str,
        _channel_type: &'a str,
        _platform_user_id: &'a str,
    ) -> std::pin::Pin<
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

#[async_trait::async_trait]
impl ChatMatrixAdapter for SlackMatrixAdapter {
    fn channel_type(&self) -> &'static str {
        "slack"
    }

    fn supports_flow_b(&self) -> bool {
        true
    }

    async fn setup_install_with_binding(
        &self,
        state: &mut ah_rest_server::state::AppState,
        workspace_id: &str,
    ) -> ChatMatrixContext {
        let mut ctx = self.setup_common(state, None).await;
        // Pre-bind the room — the attention scenario expects an
        // already-bound channel so inbound text reaches the dispatcher.
        let room_store: Arc<ChatRoomBindingStore> = state.chat_room_bindings.clone();
        let ah_user_id = ctx.extras.get("ah_user_id").cloned().unwrap_or_default();
        room_store
            .upsert(
                "slack",
                &ctx.platform_chat_or_project_id,
                DEFAULT_TENANT_ID,
                workspace_id,
                &ah_user_id,
            )
            .await
            .expect("seed slack room binding");
        ctx.workspace_id = workspace_id.to_string();
        ctx
    }

    async fn setup_install_for_flow_b(
        &self,
        state: &mut ah_rest_server::state::AppState,
        workspaces: Vec<(String, String)>,
    ) -> ChatMatrixContext {
        // Flow B: install seeded + user's private binding but NO
        // room binding.  Workspace list injected onto the dispatcher.
        let choices: Vec<WorkspaceChoice> = workspaces
            .into_iter()
            .map(|(workspace_id, display_name)| WorkspaceChoice {
                tenant_id: DEFAULT_TENANT_ID.to_string(),
                workspace_id,
                display_name,
            })
            .collect();
        self.setup_common(state, Some(choices)).await
    }

    async fn push_invocation_event(
        &self,
        addr: SocketAddr,
        ctx: &ChatMatrixContext,
        body: &str,
    ) -> anyhow::Result<()> {
        let team_id = ctx.extras.get("team_id").map(String::as_str).unwrap_or("T_MATRIX");
        let env = mention_event_envelope(
            team_id,
            &ctx.platform_chat_or_project_id,
            &ctx.platform_user_id,
            &self.next_ts(),
            body,
        );
        post_webhook(addr, &ctx.webhook_secret, &env).await
    }

    async fn push_ambient_event(
        &self,
        addr: SocketAddr,
        ctx: &ChatMatrixContext,
        body: &str,
    ) -> anyhow::Result<()> {
        let team_id = ctx.extras.get("team_id").map(String::as_str).unwrap_or("T_MATRIX");
        let env = message_event_envelope(
            team_id,
            &ctx.platform_chat_or_project_id,
            &ctx.platform_user_id,
            &self.next_ts(),
            body,
        );
        post_webhook(addr, &ctx.webhook_secret, &env).await
    }

    async fn push_bare_connect(
        &self,
        addr: SocketAddr,
        ctx: &ChatMatrixContext,
    ) -> anyhow::Result<()> {
        let team_id = ctx.extras.get("team_id").map(String::as_str).unwrap_or("T_MATRIX");
        let env = message_event_envelope(
            team_id,
            &ctx.platform_chat_or_project_id,
            &ctx.platform_user_id,
            &self.next_ts(),
            "/connect",
        );
        post_webhook(addr, &ctx.webhook_secret, &env).await
    }

    async fn push_picker_selection(
        &self,
        _addr: SocketAddr,
        _ctx: &ChatMatrixContext,
        _index: usize,
    ) -> anyhow::Result<()> {
        // Slack's Flow B picker delivers selection via a `block_actions`
        // payload, not a follow-up message.  The matrix scenario reads
        // the ephemeral's button `value` to learn the picker's
        // `<workspace_id>|<picker_id>` token; we don't try to mirror
        // the full Slack flow here, since the per-network test
        // (slack_room_flow_b_workspace_picker in slack_m3.rs) already
        // proves the click path.  The matrix Flow B scenario asserts
        // the picker text contains the workspaces — that proves the
        // CROSS-NETWORK contract on the picker side.
        anyhow::bail!(
            "slack picker selection drives via block_actions; matrix scenario \
             asserts only that the picker text contains the workspaces"
        )
    }

    async fn outbound_count(&self, ctx: &ChatMatrixContext) -> usize {
        if let Ok(mock) = ctx.mock_client.clone().downcast::<MockSlackApiClient>() {
            mock.outbox().len() + mock.ephemerals().len()
        } else {
            0
        }
    }

    async fn read_outbound_bodies(&self, ctx: &ChatMatrixContext) -> Vec<String> {
        let mut out = Vec::new();
        if let Ok(mock) = ctx.mock_client.clone().downcast::<MockSlackApiClient>() {
            // Plain post_messages: gather both the text and the blocks
            // (serialized) so the Flow B scenario can grep for the
            // workspace names that live inside Block-Kit JSON.
            for call in mock.outbox() {
                if let Some(t) = call.text {
                    out.push(t);
                }
                for b in call.blocks {
                    out.push(b.to_string());
                }
            }
            // Ephemerals carry the picker.
            for (_, _, _, blocks) in mock.ephemerals() {
                for b in blocks {
                    out.push(b.to_string());
                }
            }
        }
        out
    }
}

async fn post_webhook(
    addr: SocketAddr,
    webhook_secret: &str,
    body: &serde_json::Value,
) -> anyhow::Result<()> {
    let body_bytes = serde_json::to_vec(body)?;
    let (ts, sig) = sign_for_test(&body_bytes);
    let url = format!("http://{addr}/api/v1/chat/slack/webhook/{webhook_secret}");
    let resp = reqwest::Client::new()
        .post(&url)
        .header(SLACK_SIGNATURE_HEADER, &sig)
        .header(SLACK_TIMESTAMP_HEADER, &ts)
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .body(body_bytes)
        .send()
        .await?;
    let status = resp.status();
    anyhow::ensure!(
        status.is_success(),
        "slack webhook POST returned {}",
        status
    );
    Ok(())
}
