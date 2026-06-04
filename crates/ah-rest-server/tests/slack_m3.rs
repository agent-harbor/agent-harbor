// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Slack-Chat M3 verification tests.
//!
//! Five test entries from `specs/Public/Slack-Chat.milestones.org` M3:
//!
//! 1. `slack_room_flow_a_token_bind` — `/connect <token>` inside a
//!    Slack channel creates a `chat_room_bindings` row; subsequent
//!    `/ask` lands on the bound workspace's agent.
//! 2. `slack_room_flow_b_workspace_picker` — bare `/connect` posts a
//!    Block-Kit picker via `chat.postEphemeral`; the button click
//!    drives the binding.
//! 3. `slack_attention_buffer_vs_invoke` — table-driven over the
//!    attention classifier behaviors (in-process + one end-to-end
//!    "unbound channel silent" case).
//! 4. `slack_buffered_context_visible_to_agent` — five unaddressed
//!    messages buffered; sixth `@mention` invokes; all six rows
//!    visible in `channel_messages`.
//! 5. `slack_unbound_channel_silent` — inbound on an unbound channel
//!    generates no DB write, no outbound, no agent invocation.

use ah_bot_manager::adapters::slack::signature::{
    SLACK_SIGNATURE_HEADER, SLACK_TIMESTAMP_HEADER, compute_signature,
};
use ah_bot_manager::{
    CHAT_ROOM_BIND_SCOPE, ChannelStore, ChatBindingStore, ChatOrgInstallStore,
    ChatRoomBindingStore, CreateChannelParams, CreateOrgInstallParams, MockSlackApiClient,
    StartTokenClaims, fresh_jti,
};
use ah_core::communication::{ChatKind, ConversationContext, InboundMessage, MessageReplyContext};
use ah_local_db::{ChannelMessageFilter, ChannelMessageStore, DEFAULT_TENANT_ID, TenantContext};
use ah_rest_server::Server;
use ah_rest_server::channel_inbound::{
    HandlerReply, PickerState, WorkspaceChoice, WorkspaceListLookup, test_handler::ScriptedHandler,
};
use ah_rest_server::config::ServerConfig;
use ah_rest_server::dependencies::DefaultServerDependencies;
use ah_rest_server::group_attention::{Attention, AttentionClassifier};
use ah_rest_server::slack_inbound::{ProductionSlackDispatcher, SingleSlackClientResolver};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

const SIGNING_SECRET: &str = "test-slack-signing-secret";
const WEBHOOK_SECRET: &str = "wh-secret-slack-m3";
const TEAM_ID: &str = "T_M3";
const BOT_USER_ID: &str = "UBOT_M3";

/// Seed a `channels` row + matching Slack `chat_org_installs` row.
async fn seed_slack_install(channel_store: &dyn ChannelStore, install_store: &ChatOrgInstallStore) {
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
                "webhook_secret": WEBHOOK_SECRET,
                "signing_secret": SIGNING_SECRET,
                "bot_user_id": BOT_USER_ID,
            })),
            enterprise_id: None,
        })
        .await
        .expect("create chat_org_installs row");
}

fn sign_for_test(body: &[u8]) -> (String, String) {
    let now = chrono::Utc::now().timestamp();
    let ts = now.to_string();
    let sig = compute_signature(SIGNING_SECRET.as_bytes(), &ts, body);
    (ts, sig)
}

/// Build an `event_callback` envelope for a Slack message event.
fn message_event_envelope(
    channel_id: &str,
    channel_type_hint: &str,
    user: &str,
    ts: &str,
    text: &str,
    thread_ts: Option<&str>,
) -> serde_json::Value {
    let mut event = serde_json::json!({
        "type": "message",
        "channel": channel_id,
        "channel_type": channel_type_hint,
        "user": user,
        "ts": ts,
        "text": text,
    });
    if let Some(tt) = thread_ts {
        event["thread_ts"] = serde_json::Value::String(tt.to_string());
    }
    serde_json::json!({
        "type": "event_callback",
        "team_id": TEAM_ID,
        "event": event,
        "authorizations": [
            { "team_id": TEAM_ID, "user_id": BOT_USER_ID, "is_bot": true }
        ],
        "event_id": format!("Ev_{ts}"),
        "event_time": 1700000000,
    })
}

/// POST a JSON body to `/api/v1/chat/slack/webhook/{secret}` with a
/// valid signature.
async fn post_webhook(
    http: &reqwest::Client,
    base: &str,
    body: &serde_json::Value,
) -> reqwest::Response {
    let body_bytes = serde_json::to_vec(body).expect("serialize");
    let (ts, sig) = sign_for_test(&body_bytes);
    let url = format!("{base}/api/v1/chat/slack/webhook/{WEBHOOK_SECRET}");
    http.post(&url)
        .header(SLACK_SIGNATURE_HEADER, &sig)
        .header(SLACK_TIMESTAMP_HEADER, &ts)
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .body(body_bytes)
        .send()
        .await
        .expect("post webhook")
}

/// Sleep-poll helper.
async fn poll_until<F, Fut>(label: &str, deadline: Duration, mut f: F)
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    let end = std::time::Instant::now() + deadline;
    loop {
        if f().await {
            return;
        }
        if std::time::Instant::now() >= end {
            panic!("timed out waiting for: {label}");
        }
        tokio::time::sleep(Duration::from_millis(40)).await;
    }
}

/// Build an [`AppState`] with the production Slack dispatcher wired
/// through a per-row `MockSlackApiClient`.  Tests inject a scripted
/// `MessageHandler` so they can observe agent invocations.
struct M3Fixture {
    state: ah_rest_server::state::AppState,
    mock: Arc<MockSlackApiClient>,
    handler_rx: tokio::sync::mpsc::UnboundedReceiver<(
        InboundMessage,
        ah_rest_server::channel_inbound::HandlerContext,
    )>,
}

async fn build_fixture(replies: Vec<Option<HandlerReply>>) -> M3Fixture {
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

    let (handler, handler_rx) = ScriptedHandler::new(replies);

    let mock = Arc::new(MockSlackApiClient::new());
    state.slack_api_per_row = Some(Arc::new(SingleSlackClientResolver {
        client: mock.clone(),
    }));

    let dispatcher = ProductionSlackDispatcher::new(
        state.db.clone(),
        TenantContext::default(),
        state.chat_bindings.clone(),
        state.chat_room_bindings.clone(),
        state.start_token_signer.clone(),
        state.start_token_seen.clone() as Arc<dyn ah_bot_manager::JtiSeenSet>,
        handler,
        state.chat_picker_state.clone(),
    )
    .with_bot_user_id(BOT_USER_ID);

    state.slack_dispatcher = Some(Arc::new(dispatcher));

    M3Fixture {
        state,
        mock,
        handler_rx,
    }
}

/// Mint a Slack room-bind JWT directly via the state's signer.
fn mint_slack_room_token(
    state: &ah_rest_server::state::AppState,
    workspace_id: &str,
    ttl_secs: i64,
) -> (String, StartTokenClaims) {
    let now = chrono::Utc::now().timestamp();
    let claims = StartTokenClaims {
        network: "slack".to_string(),
        tenant_id: DEFAULT_TENANT_ID.to_string(),
        ah_user_id: DEFAULT_TENANT_ID.to_string(),
        scope: CHAT_ROOM_BIND_SCOPE.to_string(),
        exp: now + ttl_secs,
        iat: now,
        jti: fresh_jti(),
        bot_channel_id: None,
        workspace_id: Some(workspace_id.to_string()),
    };
    let token = state.start_token_signer.sign(&claims).expect("sign");
    (token, claims)
}

// ---------------------------------------------------------------------------
// Test 1: Flow A — workspace admin token consumed in channel
// ---------------------------------------------------------------------------

/// `slack_room_flow_a_token_bind` — `/connect <token>` in a channel
/// inserts a `chat_room_bindings` row.  A follow-up `/ask` arrives at
/// the bound workspace's agent.
#[tokio::test(flavor = "multi_thread")]
async fn slack_room_flow_a_token_bind() {
    let _ = tracing_subscriber::fmt::try_init();

    let fixture = build_fixture(vec![Some(HandlerReply::text("agent says hi"))]).await;
    let M3Fixture {
        state,
        mock,
        mut handler_rx,
    } = fixture;

    let workspace_id = "ws-A";
    let (token, claims) = mint_slack_room_token(&state, workspace_id, 300);

    let room_store: Arc<ChatRoomBindingStore> = state.chat_room_bindings.clone();

    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        database_path: ":memory:".to_string(),
        ..ServerConfig::default()
    };
    let server = Server::with_state(config, state).await.expect("server");
    let bound = server.bind().await.expect("bind");
    let addr = bound.local_addr();
    let serve = tokio::spawn(async move {
        let _ = bound.serve().await;
    });

    let base = format!("http://{addr}");
    let http = reqwest::Client::new();

    let channel_id = "C_FLOWA";

    // Step 1: post `/connect <token>` to the webhook.
    let env = message_event_envelope(
        channel_id,
        "channel",
        "U_HUMAN_A",
        "1700000001.000100",
        &format!("/connect {token}"),
        None,
    );
    let resp = post_webhook(&http, &base, &env).await;
    assert_eq!(resp.status().as_u16(), 200, "/connect <token> returns 200");

    // Wait for the binding row.
    poll_until(
        "chat_room_bindings row for the channel",
        Duration::from_secs(8),
        || {
            let store = room_store.clone();
            async move {
                store
                    .get_active("slack", channel_id)
                    .await
                    .ok()
                    .flatten()
                    .map(|b| b.is_active())
                    .unwrap_or(false)
            }
        },
    )
    .await;

    let binding = room_store.get_active("slack", channel_id).await.expect("get").expect("present");
    assert_eq!(binding.channel_type, "slack");
    assert_eq!(binding.platform_chat_id, channel_id);
    assert_eq!(binding.workspace_id, workspace_id);
    assert_eq!(binding.tenant_id, claims.tenant_id);
    assert_eq!(binding.bound_by_ah_user_id, claims.ah_user_id);

    // The dispatcher posted a "Connected to workspace ws-A." reply.
    poll_until(
        "connect confirmation in mock outbox",
        Duration::from_secs(5),
        || {
            let mock = mock.clone();
            async move {
                mock.outbox().iter().any(|m| {
                    m.channel == channel_id
                        && m.text
                            .as_deref()
                            .map(|t| {
                                t.contains("Connected to workspace") && t.contains(workspace_id)
                            })
                            .unwrap_or(false)
                })
            }
        },
    )
    .await;

    // Step 2: send a `/ask hello` follow-up.  The dispatcher should
    // route it to the agent handler (Invoke classification).
    let env = message_event_envelope(
        channel_id,
        "channel",
        "U_HUMAN_A",
        "1700000002.000200",
        "/ask hello",
        None,
    );
    let resp = post_webhook(&http, &base, &env).await;
    assert_eq!(resp.status().as_u16(), 200);

    let (inbound, ctx) = tokio::time::timeout(Duration::from_secs(5), handler_rx.recv())
        .await
        .expect("handler observed inbound within timeout")
        .expect("recv");
    assert_eq!(inbound.content, "/ask hello");
    assert_eq!(ctx.tenant.tenant_id().as_str(), claims.tenant_id);

    // The agent's reply also went out.
    poll_until("agent reply in mock outbox", Duration::from_secs(5), || {
        let mock = mock.clone();
        async move {
            mock.outbox().iter().any(|m| {
                m.channel == channel_id
                    && m.text.as_deref().map(|t| t.contains("agent says hi")).unwrap_or(false)
            })
        }
    })
    .await;

    serve.abort();
}

// ---------------------------------------------------------------------------
// Test 2: Flow B — workspace picker via Block-Kit ephemeral
// ---------------------------------------------------------------------------

/// Workspace lookup that returns a fixed list.  Used to drive the
/// picker assertion.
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

/// `slack_room_flow_b_workspace_picker` — bare `/connect` in a Slack
/// channel triggers `chat.postEphemeral` with a Block-Kit workspace
/// picker.  Clicking a button delivers a `block_actions` payload that
/// inserts the binding.
#[tokio::test(flavor = "multi_thread")]
async fn slack_room_flow_b_workspace_picker() {
    let _ = tracing_subscriber::fmt::try_init();

    let mut fixture = build_fixture(Vec::new()).await;

    // Seed the user's private binding.
    let chat_bindings: Arc<ChatBindingStore> = fixture.state.chat_bindings.clone();
    let slack_user_id = "U_FLOWB";
    chat_bindings
        .upsert(
            "slack",
            slack_user_id,
            "D_FLOWB",
            DEFAULT_TENANT_ID,
            "ah-user-flowb",
        )
        .await
        .expect("user binding");

    // Inject the workspace list.
    let choices = vec![
        WorkspaceChoice {
            tenant_id: DEFAULT_TENANT_ID.to_string(),
            workspace_id: "ws-1".to_string(),
            display_name: "acme/web".to_string(),
        },
        WorkspaceChoice {
            tenant_id: DEFAULT_TENANT_ID.to_string(),
            workspace_id: "ws-2".to_string(),
            display_name: "acme/infra".to_string(),
        },
    ];

    // Rebuild the dispatcher with the workspace list bound.
    let dispatcher = ProductionSlackDispatcher::new(
        fixture.state.db.clone(),
        TenantContext::default(),
        fixture.state.chat_bindings.clone(),
        fixture.state.chat_room_bindings.clone(),
        fixture.state.start_token_signer.clone(),
        fixture.state.start_token_seen.clone() as Arc<dyn ah_bot_manager::JtiSeenSet>,
        {
            let (h, rx) = ScriptedHandler::new(Vec::<Option<HandlerReply>>::new());
            fixture.handler_rx = rx;
            h
        },
        fixture.state.chat_picker_state.clone(),
    )
    .with_bot_user_id(BOT_USER_ID)
    .with_workspace_list(Arc::new(FixedWorkspaceList {
        choices: choices.clone(),
    }));
    fixture.state.slack_dispatcher = Some(Arc::new(dispatcher));

    let room_store: Arc<ChatRoomBindingStore> = fixture.state.chat_room_bindings.clone();
    let mock = fixture.mock.clone();
    let picker_state: PickerState = fixture.state.chat_picker_state.clone();

    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        database_path: ":memory:".to_string(),
        ..ServerConfig::default()
    };
    let server = Server::with_state(config, fixture.state).await.expect("server");
    let bound = server.bind().await.expect("bind");
    let addr = bound.local_addr();
    let serve = tokio::spawn(async move {
        let _ = bound.serve().await;
    });

    let base = format!("http://{addr}");
    let http = reqwest::Client::new();

    let channel_id = "C_FLOWB";

    // Step 1: bare `/connect`.
    let env = message_event_envelope(
        channel_id,
        "channel",
        slack_user_id,
        "1700001001.000100",
        "/connect",
        None,
    );
    let resp = post_webhook(&http, &base, &env).await;
    assert_eq!(resp.status().as_u16(), 200);

    // Wait for the ephemeral to arrive.
    poll_until("ephemeral picker recorded", Duration::from_secs(8), || {
        let mock = mock.clone();
        async move { !mock.ephemerals().is_empty() }
    })
    .await;

    let ephemerals = mock.ephemerals();
    assert_eq!(ephemerals.len(), 1, "exactly one postEphemeral recorded");
    let (_, eph_channel, eph_user, eph_blocks) = &ephemerals[0];
    assert_eq!(eph_channel, channel_id);
    assert_eq!(eph_user, slack_user_id);

    // Find the actions block + its button elements; assert each
    // button carries `action_id = "ah_room_bind"` and the value is
    // `<workspace_id>|<picker_id>`.
    let actions_block = eph_blocks
        .iter()
        .find(|b| b.get("type").and_then(|v| v.as_str()) == Some("actions"))
        .expect("actions block present");
    let elements = actions_block
        .get("elements")
        .and_then(|v| v.as_array())
        .expect("elements array");
    assert_eq!(elements.len(), 2, "two buttons for two workspaces");
    let mut button_values: Vec<String> = Vec::new();
    for el in elements {
        assert_eq!(
            el.get("action_id").and_then(|v| v.as_str()),
            Some("ah_room_bind"),
            "every button has action_id=ah_room_bind"
        );
        button_values.push(el.get("value").and_then(|v| v.as_str()).expect("value").to_string());
    }
    assert!(
        button_values.iter().any(|v| v.starts_with("ws-1|")),
        "ws-1 button present"
    );
    assert!(
        button_values.iter().any(|v| v.starts_with("ws-2|")),
        "ws-2 button present"
    );
    // Picker state captured — verified indirectly by the
    // button-click assertion below (consume_by_workspace would
    // return None if the picker entry wasn't populated).
    let _ = picker_state; // silence unused warning

    // Step 2: click the first button (`ws-1`).  POST a block_actions
    // payload mirroring Slack's interactivity callback shape.
    let first_button_value = button_values
        .iter()
        .find(|v| v.starts_with("ws-1|"))
        .expect("ws-1 button value")
        .clone();
    let block_actions = serde_json::json!({
        "type": "block_actions",
        "user": { "id": slack_user_id },
        "team": { "id": TEAM_ID },
        "channel": { "id": channel_id },
        "actions": [
            {
                "action_id": "ah_room_bind",
                "type": "button",
                "value": first_button_value,
            }
        ],
    });
    let resp = post_webhook(&http, &base, &block_actions).await;
    assert_eq!(
        resp.status().as_u16(),
        200,
        "block_actions returns 200; got {}",
        resp.status()
    );

    // Binding row appears.
    poll_until("ws-1 binding row appears", Duration::from_secs(5), || {
        let store = room_store.clone();
        async move {
            store
                .get_active("slack", channel_id)
                .await
                .ok()
                .flatten()
                .map(|b| b.is_active() && b.workspace_id == "ws-1")
                .unwrap_or(false)
        }
    })
    .await;

    let binding = room_store.get_active("slack", channel_id).await.expect("get").expect("present");
    assert_eq!(binding.workspace_id, "ws-1");
    assert_eq!(binding.tenant_id, DEFAULT_TENANT_ID);
    assert_eq!(binding.bound_by_ah_user_id, "ah-user-flowb");

    serve.abort();
}

// ---------------------------------------------------------------------------
// Test 3: Attention classifier — buffer vs invoke (table-driven + one E2E)
// ---------------------------------------------------------------------------

/// `slack_attention_buffer_vs_invoke` — Table-driven over plain text,
/// `@bot` mention via parsed mentions, reply-to-bot, `/ask`, and an
/// end-to-end "plain text in unbound channel → silent" check (the
/// last case is the only one that needs to round-trip through the
/// webhook).
#[tokio::test(flavor = "multi_thread")]
async fn slack_attention_buffer_vs_invoke() {
    let _ = tracing_subscriber::fmt::try_init();

    let classifier = AttentionClassifier::new(
        BOT_USER_ID.to_string(),
        String::new(),
        AttentionClassifier::default_slash_commands(),
    );

    fn group_msg(text: &str) -> InboundMessage {
        InboundMessage {
            content: text.to_string(),
            sender: "U_HUMAN".to_string(),
            platform_user_id: Some("U_HUMAN".to_string()),
            channel_type: "slack".to_string(),
            conversation: Some(ConversationContext {
                conversation_id: "C_TEST".to_string(),
                thread_id: Some("1700000000.000100".to_string()),
                channel_type: "slack".to_string(),
                reply_to: None,
                chat_kind: Some(ChatKind::Channel),
            }),
            timestamp: 1700000000,
            mentions: Vec::new(),
            reply_to: None,
        }
    }

    // Plain text — Buffer.
    let m = group_msg("just chatting about lunch");
    assert_eq!(classifier.classify(&m), Attention::Buffer);

    // `@bot` mention via parsed `mentions` (Slack's `<@UBOT>` form is
    // surfaced as the user id string).
    let mut m = group_msg("hey can you look at this");
    m.mentions = vec![BOT_USER_ID.to_string()];
    assert_eq!(classifier.classify(&m), Attention::Invoke);

    // Reply to one of the bot's messages.
    let mut m = group_msg("yes please");
    m.reply_to = Some(MessageReplyContext {
        platform_user_id: BOT_USER_ID.to_string(),
        message_id: "1700000000.000099".to_string(),
    });
    assert_eq!(classifier.classify(&m), Attention::Invoke);

    // `/ask` slash command at start.
    let m = group_msg("/ask what is the status");
    assert_eq!(classifier.classify(&m), Attention::Invoke);

    // `/work` and `/status` similarly.
    let m = group_msg("/work on the bug");
    assert_eq!(classifier.classify(&m), Attention::Invoke);
    let m = group_msg("/status");
    assert_eq!(classifier.classify(&m), Attention::Invoke);

    // Plain `@text` lookalike (text-only @, no parsed mention entity).
    let m = group_msg("hi @AgentHarborBot what's up");
    assert_eq!(
        classifier.classify(&m),
        Attention::Buffer,
        "text-only `@bot` MUST NOT invoke (parsed entity required)"
    );

    // End-to-end: plain text in an unbound Slack channel — no buffer,
    // no reply.  This is also covered by `slack_unbound_channel_silent`
    // but having the unified table here keeps the M3 verification
    // single-test atomic per the spec.
    let fixture = build_fixture(vec![Some(HandlerReply::text("should not fire"))]).await;
    let M3Fixture {
        state,
        mock,
        handler_rx: _handler_rx,
    } = fixture;

    let db = state.db.clone();
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        database_path: ":memory:".to_string(),
        ..ServerConfig::default()
    };
    let server = Server::with_state(config, state).await.expect("server");
    let bound = server.bind().await.expect("bind");
    let addr = bound.local_addr();
    let serve = tokio::spawn(async move {
        let _ = bound.serve().await;
    });

    let base = format!("http://{addr}");
    let http = reqwest::Client::new();

    let env = message_event_envelope(
        "C_UNBOUND_T3",
        "channel",
        "U_HUMAN",
        "1700099999.000100",
        "just casual conversation",
        None,
    );
    let resp = post_webhook(&http, &base, &env).await;
    assert_eq!(resp.status().as_u16(), 200);

    // Give the dispatcher a beat to run.
    tokio::time::sleep(Duration::from_millis(150)).await;

    // No outbound.
    assert!(
        mock.outbox().is_empty(),
        "unbound channel must not produce outbound; got {:?}",
        mock.outbox()
    );

    // No channel_messages row.
    let tenant = TenantContext::default();
    let store = ChannelMessageStore::new(db.pool(), &tenant);
    let rows = store
        .list(&ChannelMessageFilter {
            channel_type: Some("slack".to_string()),
            conversation_id: Some("C_UNBOUND_T3".to_string()),
            ..Default::default()
        })
        .await
        .expect("list");
    assert!(
        rows.is_empty(),
        "unbound channel must not buffer; got {} rows",
        rows.len()
    );

    serve.abort();
}

// ---------------------------------------------------------------------------
// Test 4: Buffered context visible to the agent
// ---------------------------------------------------------------------------

/// `slack_buffered_context_visible_to_agent` — five unaddressed
/// messages buffer to `channel_messages`; the sixth, an `@bot`
/// mention, invokes the agent.  Assert all six inbound rows are
/// present.
#[tokio::test(flavor = "multi_thread")]
async fn slack_buffered_context_visible_to_agent() {
    let _ = tracing_subscriber::fmt::try_init();

    let fixture = build_fixture(vec![Some(HandlerReply::text("got it"))]).await;
    let M3Fixture {
        state,
        mock: _mock,
        mut handler_rx,
    } = fixture;

    // Pre-seed a binding so the dispatcher routes messages to the
    // bound workspace's agent.
    let channel_id = "C_BUFFER";
    let room_store: Arc<ChatRoomBindingStore> = state.chat_room_bindings.clone();
    room_store
        .upsert(
            "slack",
            channel_id,
            DEFAULT_TENANT_ID,
            "ws-buffer",
            "ah-user-buffer",
        )
        .await
        .expect("seed binding");

    let db = state.db.clone();
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        database_path: ":memory:".to_string(),
        ..ServerConfig::default()
    };
    let server = Server::with_state(config, state).await.expect("server");
    let bound = server.bind().await.expect("bind");
    let addr = bound.local_addr();
    let serve = tokio::spawn(async move {
        let _ = bound.serve().await;
    });

    let base = format!("http://{addr}");
    let http = reqwest::Client::new();

    // Five unaddressed messages.
    for i in 0..5 {
        let env = message_event_envelope(
            channel_id,
            "channel",
            "U_HUMAN_B",
            &format!("1700020000.{:06}", i + 1),
            &format!("ambient chat #{}", i + 1),
            None,
        );
        let resp = post_webhook(&http, &base, &env).await;
        assert_eq!(resp.status().as_u16(), 200);
    }

    // Sixth: an `@bot` mention (parsed mention path).
    let env = serde_json::json!({
        "type": "event_callback",
        "team_id": TEAM_ID,
        "event": {
            "type": "message",
            "channel": channel_id,
            "channel_type": "channel",
            "user": "U_HUMAN_B",
            "ts": "1700020000.000006",
            "text": format!("<@{BOT_USER_ID}> what was just discussed?"),
        },
        "authorizations": [
            { "team_id": TEAM_ID, "user_id": BOT_USER_ID, "is_bot": true }
        ],
        "event_id": "Ev_buffer_6",
        "event_time": 1700020000,
    });
    let resp = post_webhook(&http, &base, &env).await;
    assert_eq!(resp.status().as_u16(), 200);

    // Wait for the agent handler to observe the 6th message.
    let (inbound, _ctx) = tokio::time::timeout(Duration::from_secs(5), handler_rx.recv())
        .await
        .expect("handler must observe the 6th message")
        .expect("recv");
    assert!(
        inbound.content.contains("what was just discussed"),
        "6th message reached the handler: {}",
        inbound.content
    );

    // Give the dispatcher a beat to persist the outbound row.
    tokio::time::sleep(Duration::from_millis(150)).await;

    // Assert all 6 inbound rows are in channel_messages under the
    // bound workspace's tenant (DEFAULT_TENANT_ID here).
    let tenant = TenantContext::default();
    let store = ChannelMessageStore::new(db.pool(), &tenant);
    let rows = store
        .list(&ChannelMessageFilter {
            channel_type: Some("slack".to_string()),
            conversation_id: Some(channel_id.to_string()),
            ..Default::default()
        })
        .await
        .expect("list");
    let inbound_rows: Vec<_> = rows
        .iter()
        .filter(|r| matches!(r.direction, ah_local_db::ChannelMessageDirection::Inbound))
        .collect();
    assert_eq!(
        inbound_rows.len(),
        6,
        "all 6 inbound messages buffered to channel_messages"
    );
    // The 5 ambient + the 6th @mention are all present.
    let texts: Vec<_> = inbound_rows.iter().map(|r| r.content.clone()).collect();
    for i in 1..=5 {
        assert!(
            texts.iter().any(|t| t.contains(&format!("ambient chat #{i}"))),
            "ambient #{i} present in buffered rows: {texts:?}"
        );
    }
    assert!(
        texts.iter().any(|t| t.contains("what was just discussed")),
        "6th @mention present in buffered rows: {texts:?}"
    );

    serve.abort();
}

// ---------------------------------------------------------------------------
// Test 5: Unbound channel — silent
// ---------------------------------------------------------------------------

/// `slack_unbound_channel_silent` — inbound on an unbound Slack
/// channel must produce no outbound call, no `channel_messages` row,
/// and no agent invocation.
#[tokio::test(flavor = "multi_thread")]
async fn slack_unbound_channel_silent() {
    let _ = tracing_subscriber::fmt::try_init();

    // The handler is configured to reply if invoked — if any of the
    // assertions below catch an invocation, the test fails.
    let fixture = build_fixture(vec![Some(HandlerReply::text("should never fire"))]).await;
    let M3Fixture {
        state,
        mock,
        mut handler_rx,
    } = fixture;

    let db = state.db.clone();
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        database_path: ":memory:".to_string(),
        ..ServerConfig::default()
    };
    let server = Server::with_state(config, state).await.expect("server");
    let bound = server.bind().await.expect("bind");
    let addr = bound.local_addr();
    let serve = tokio::spawn(async move {
        let _ = bound.serve().await;
    });

    let base = format!("http://{addr}");
    let http = reqwest::Client::new();

    let channel_id = "C_UNBOUND_M3";

    // Plain message + an @mention — neither should fire anything.
    for (i, text) in ["hello world", &format!("<@{BOT_USER_ID}> heya")].iter().enumerate() {
        let env = message_event_envelope(
            channel_id,
            "channel",
            "U_HUMAN_X",
            &format!("1700030000.{:06}", i + 1),
            text,
            None,
        );
        let resp = post_webhook(&http, &base, &env).await;
        assert_eq!(resp.status().as_u16(), 200);
    }

    // Give the dispatcher a beat.
    tokio::time::sleep(Duration::from_millis(200)).await;

    // No outbound chat.postMessage / postEphemeral.
    assert!(
        mock.outbox().is_empty(),
        "unbound channel: no outbound chat.postMessage; got {:?}",
        mock.outbox()
    );
    assert!(
        mock.ephemerals().is_empty(),
        "unbound channel: no chat.postEphemeral; got {:?}",
        mock.ephemerals()
    );

    // No channel_messages row.
    let tenant = TenantContext::default();
    let store = ChannelMessageStore::new(db.pool(), &tenant);
    let rows = store
        .list(&ChannelMessageFilter {
            channel_type: Some("slack".to_string()),
            conversation_id: Some(channel_id.to_string()),
            ..Default::default()
        })
        .await
        .expect("list");
    assert!(
        rows.is_empty(),
        "unbound channel: no channel_messages rows; got {} rows",
        rows.len()
    );

    // No agent invocation.
    let observed = tokio::time::timeout(Duration::from_millis(150), handler_rx.recv())
        .await
        .ok()
        .flatten();
    assert!(
        observed.is_none(),
        "unbound channel: handler MUST NOT be invoked; observed: {:?}",
        observed.map(|(m, _)| m.content)
    );

    serve.abort();
}
