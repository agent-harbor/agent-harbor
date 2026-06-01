// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! End-to-end integration test for the Telegram-style chat dispatcher.
//!
//! Exercises the exact code path an end user hits when they register a
//! Telegram bot and then send the bot a message:
//!
//! 1. The test seeds the M1 DB-backed channel registry directly:
//!    inserts a `tenant_data_keys` row + a `channels` row + an
//!    encrypted `channel_secrets` row pinned to `chat_id=42`.  No
//!    `.ah/channels.toml` is involved — the filesystem registry was
//!    retired in M1.
//! 2. A wiremock server stands in for `api.telegram.org`; the test points
//!    `TelegramChannel` at it via the `AH_TELEGRAM_BASE_URL` env var.
//! 3. The real `ah_rest_server::Server::with_state` is booted in-process
//!    against the seeded in-memory SQLite database.  Its dispatcher's
//!    `MessageHandler` is swapped for a scripted one that returns a known
//!    reply.
//! 4. The wiremock instance is scripted to return one Telegram-style
//!    `getUpdates` response with a `chat_id=42` message, then empty results.
//! 5. The test waits for wiremock to receive a `sendMessage` POST and
//!    asserts the reply round-tripped: payload `chat_id`, text content,
//!    and `reply_to_message_id` (threaded reply set from the inbound
//!    message_id) are all correct.
//!
//! This is the cross-suite integration test described in
//! `docs/contributors/Designing-Automated-Tests.md` for "REST endpoint"
//! changes that add a long-running background task.
//!
//! `AH_TELEGRAM_BASE_URL` is process-global, so the test must run
//! serially with respect to any other test that reads the same env var.
//! `#[serial_test::serial]` enforces that.

use ah_core::communication::InboundMessage;
use ah_rest_server::Server;
use ah_rest_server::channel_inbound::{HandlerContext, HandlerReply, MessageHandler};
use ah_rest_server::config::ServerConfig;
use ah_rest_server::dependencies::DefaultServerDependencies;
use ah_scenario_format::{Scenario, ScenarioLoader, ScenarioSource};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;
use tempfile::TempDir;
use wiremock::matchers::{method, path_regex};
use wiremock::{Mock, MockServer, ResponseTemplate};

const BOT_TOKEN: &str = "test-token";
const CHAT_ID: i64 = 42;
const INBOUND_MESSAGE_ID: i64 = 777;

/// Scenario YAML driven by `mock-agent`'s `ScenarioAgent` for this test.
/// The assistant reply text in this file is asserted verbatim below.
const TELEGRAM_CHAT_SCENARIO: &str = "../../tests/scenarios/mock-agent/telegram_chat_scenario.yaml";

/// Load the scenario YAML once at test setup so the handler doesn't pay the
/// disk-read cost per inbound message.
fn load_scenario(path: &Path) -> Arc<Scenario> {
    let loader = ScenarioLoader::from_sources([ScenarioSource::File(path.to_path_buf())])
        .expect("ScenarioLoader::from_sources");
    let record = loader
        .scenarios()
        .first()
        .expect("scenario file should contain at least one scenario")
        .clone();
    Arc::new(record.scenario)
}

/// A `MessageHandler` that drives a real `mock_agent::ScenarioAgent` over an
/// in-process ACP connection for every inbound message.
///
/// This is the agent side an end user would hit if they wired the dispatcher
/// to spawn `mock-agent` (or any other ACP-compliant agent).  The pattern
/// mirrors `crates/mock-agent/tests/acp_integration.rs`: build a
/// `ScenarioAgent` from the YAML, wire it to a `ClientSideConnection` via
/// `piper::pipe`s, send the inbound text as a `session/prompt`, and capture
/// the agent's `AgentMessageChunk` notifications to reconstruct the reply.
struct MockAgentScenarioHandler {
    scenario: Arc<Scenario>,
}

impl MockAgentScenarioHandler {
    fn new(scenario_path: PathBuf) -> Arc<Self> {
        Arc::new(Self {
            scenario: load_scenario(&scenario_path),
        })
    }
}

#[derive(Clone, Default)]
struct CapturingClient {
    notifications: Arc<tokio::sync::Mutex<Vec<agent_client_protocol_schema::SessionNotification>>>,
}

#[async_trait::async_trait(?Send)]
impl agent_client_protocol::Client for CapturingClient {
    async fn request_permission(
        &self,
        _args: agent_client_protocol_schema::RequestPermissionRequest,
    ) -> Result<
        agent_client_protocol_schema::RequestPermissionResponse,
        agent_client_protocol_schema::Error,
    > {
        Err(agent_client_protocol_schema::Error::method_not_found())
    }

    async fn session_notification(
        &self,
        args: agent_client_protocol_schema::SessionNotification,
    ) -> Result<(), agent_client_protocol_schema::Error> {
        self.notifications.lock().await.push(args);
        Ok(())
    }
}

#[async_trait::async_trait]
impl MessageHandler for MockAgentScenarioHandler {
    async fn handle(
        &self,
        message: &InboundMessage,
        _ctx: &HandlerContext,
    ) -> anyhow::Result<Option<HandlerReply>> {
        let scenario = self.scenario.clone();
        let inbound_text = message.content.clone();

        // ACP's `Agent`/`Client` traits are `?Send`, so the connection loop
        // must run on a single-threaded runtime with a `LocalSet`.  Spawn a
        // dedicated OS thread per inbound message, host a current-thread
        // tokio runtime + LocalSet there, and shuttle the reply back via a
        // oneshot.  Keeps the dispatcher's outer `MessageHandler::handle`
        // future `Send` as required by the trait.
        let (reply_tx, reply_rx) = tokio::sync::oneshot::channel();
        std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("current_thread runtime");
            let result: anyhow::Result<String> = rt.block_on(async move {
                tokio::task::LocalSet::new()
                    .run_until(run_scenario_once(scenario, inbound_text))
                    .await
            });
            let _ = reply_tx.send(result);
        });

        let reply = reply_rx
            .await
            .map_err(|e| anyhow::anyhow!("scenario handler thread crashed: {e}"))??;
        if reply.is_empty() {
            Ok(None)
        } else {
            Ok(Some(HandlerReply::text(reply)))
        }
    }
}

async fn run_scenario_once(
    scenario: Arc<Scenario>,
    inbound_text: String,
) -> anyhow::Result<String> {
    use agent_client_protocol::Agent;
    use agent_client_protocol_schema::{
        ClientCapabilities, ContentBlock, InitializeRequest, NewSessionRequest, PromptRequest,
        SessionId, TextContent,
    };
    use mock_agent::executor::{ScenarioAgent, ScenarioExecutor};
    use tokio::sync::mpsc;

    let executor = ScenarioExecutor::new(scenario);
    let transcript = executor.to_acp_transcript(None, None, None, None);
    let agent = ScenarioAgent::new(transcript);

    let (client_to_agent_rx, client_to_agent_tx) = piper::pipe(8192);
    let (agent_to_client_rx, agent_to_client_tx) = piper::pipe(8192);

    let client = CapturingClient::default();

    let (agent_conn, agent_io) = agent_client_protocol::AgentSideConnection::new(
        agent.clone(),
        client_to_agent_tx,
        agent_to_client_rx,
        |fut| {
            tokio::task::spawn_local(fut);
        },
    );

    let (client_conn, client_io) = agent_client_protocol::ClientSideConnection::new(
        client.clone(),
        agent_to_client_tx,
        client_to_agent_rx,
        |fut| {
            tokio::task::spawn_local(fut);
        },
    );

    // Pump scenario notifications from the agent into the agent-side
    // connection so the client sees `session/update` frames.
    let (note_tx, mut note_rx) = mpsc::unbounded_channel();
    agent.set_notifier(note_tx).await;
    tokio::task::spawn_local(async move {
        while let Some(note) = note_rx.recv().await {
            let _ = agent_conn.notify(
                agent_client_protocol::CLIENT_METHOD_NAMES.session_update,
                Some(agent_client_protocol_schema::AgentNotification::SessionNotification(note)),
            );
        }
    });

    tokio::task::spawn_local(agent_io);
    tokio::task::spawn_local(client_io);

    client_conn
        .initialize(InitializeRequest {
            protocol_version: agent_client_protocol_schema::VERSION,
            client_capabilities: ClientCapabilities::default(),
            meta: None,
        })
        .await
        .map_err(|e| anyhow::anyhow!("ACP initialize failed: {e:?}"))?;

    client_conn
        .new_session(NewSessionRequest {
            mcp_servers: vec![],
            cwd: std::path::PathBuf::from("/tmp"),
            meta: None,
        })
        .await
        .map_err(|e| anyhow::anyhow!("ACP new_session failed: {e:?}"))?;

    client_conn
        .prompt(PromptRequest {
            session_id: SessionId(Arc::from("mock-session")),
            prompt: vec![ContentBlock::Text(TextContent {
                annotations: None,
                text: inbound_text,
                meta: None,
            })],
            meta: None,
        })
        .await
        .map_err(|e| anyhow::anyhow!("ACP prompt failed: {e:?}"))?;

    // The scenario agent emits notifications synchronously inside the
    // prompt response; a few yields let the in-process io tasks drain
    // them before we read.
    for _ in 0..16 {
        tokio::task::yield_now().await;
    }

    let notes = client.notifications.lock().await;
    let mut reply = String::new();
    for note in notes.iter() {
        if let agent_client_protocol_schema::SessionUpdate::AgentMessageChunk {
            content: ContentBlock::Text(text),
        } = &note.update
        {
            reply.push_str(&text.text);
        }
    }
    Ok(reply)
}

/// Seed the M1 DB-backed channel registry directly.
///
/// Inserts the per-tenant DEK + the `channels` row + the encrypted
/// `channel_secrets` row that the dispatcher reads at startup.  This is
/// the M1 replacement for the pre-M1 `.ah/channels.toml` write.
async fn seed_telegram_channel(
    store: &dyn ah_bot_manager::ChannelStore,
    tenant: &ah_local_db::TenantContext,
) {
    let params = ah_bot_manager::CreateChannelParams {
        id: None,
        channel_type: "telegram".to_string(),
        chat_id: Some(CHAT_ID.to_string()),
        purpose: None,
        token: Some(BOT_TOKEN.to_string()),
        agent: None,
        workspace_path: None,
        model: None,
        config: std::collections::HashMap::new(),
    };
    store.create(tenant, &params).await.expect("seed telegram channel");
}

/// First request to `getUpdates` returns one message; later requests return
/// an empty result.  Wiremock matches Mocks by registration order, so a
/// custom [`Respond`] impl that switches on a counter is the simplest way
/// to encode "one message then empty" within a single mock.
struct GetUpdatesResponder {
    counter: Arc<AtomicUsize>,
}

impl wiremock::Respond for GetUpdatesResponder {
    fn respond(&self, _req: &wiremock::Request) -> ResponseTemplate {
        let n = self.counter.fetch_add(1, Ordering::SeqCst);
        if n == 0 {
            ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "ok": true,
                "result": [{
                    "update_id": 1,
                    "message": {
                        "message_id": INBOUND_MESSAGE_ID,
                        "from": { "id": 1001, "username": "alice" },
                        "chat": { "id": CHAT_ID },
                        "date": 1700000000_i64,
                        "text": "hello agent harbor"
                    }
                }]
            }))
        } else {
            ResponseTemplate::new(200)
                .set_body_json(serde_json::json!({ "ok": true, "result": [] }))
                // Slow the polling down so wiremock doesn't burn CPU after
                // the message has been delivered.
                .set_delay(Duration::from_millis(200))
        }
    }
}

async fn mount_get_updates(server: &MockServer) {
    Mock::given(method("GET"))
        .and(path_regex(r"^/bot.*/getUpdates$"))
        .respond_with(GetUpdatesResponder {
            counter: Arc::new(AtomicUsize::new(0)),
        })
        .mount(server)
        .await;
}

async fn mount_send_message(server: &MockServer) {
    Mock::given(method("POST"))
        .and(path_regex(r"^/bot.*/sendMessage$"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(serde_json::json!({ "ok": true, "result": { "message_id": 99 } })),
        )
        .mount(server)
        .await;
}

/// Poll wiremock until the `sendMessage` endpoint receives at least one
/// request, or `timeout` elapses.
async fn wait_for_send(server: &MockServer, timeout: Duration) -> Option<wiremock::Request> {
    let deadline = std::time::Instant::now() + timeout;
    loop {
        let received = server.received_requests().await.unwrap_or_default();
        if let Some(req) = received.into_iter().find(|r| {
            r.method.as_str().eq_ignore_ascii_case("POST") && r.url.path().ends_with("/sendMessage")
        }) {
            return Some(req);
        }
        if std::time::Instant::now() >= deadline {
            return None;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
#[serial_test::serial]
async fn telegram_inbound_reaches_agent_and_reply_is_sent() {
    let _ = tracing_subscriber::fmt::try_init();

    // ---- Set up the workspace and wiremock ----
    let workspace = TempDir::new().expect("tempdir");
    // No .ah/channels.toml needed; M1 reads channels from the DB.

    let telegram_mock = MockServer::start().await;
    mount_get_updates(&telegram_mock).await;
    mount_send_message(&telegram_mock).await;

    // SAFETY: env var mutation is process-global; the test is `#[serial]`
    // to avoid races with other tests reading AH_TELEGRAM_BASE_URL.
    unsafe {
        std::env::set_var("AH_TELEGRAM_BASE_URL", telegram_mock.uri());
    }

    // ---- Build the REST server in-process ----
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        database_path: ":memory:".to_string(),
        workspace_root: Some(workspace.path().to_path_buf()),
        ..ServerConfig::default()
    };

    // We need to seed the DB *before* Server::with_state runs, because
    // the dispatcher snapshot and the shared ChannelRouter are both
    // built from the DB at startup.  Build the state ourselves so we
    // can seed the channel via the store, then re-build the router so
    // it picks up the seeded row.
    let mut state =
        DefaultServerDependencies::new(config.clone()).await.expect("deps").into_state();
    seed_telegram_channel(
        state.channel_store.as_ref(),
        &ah_local_db::TenantContext::default(),
    )
    .await;
    // Rebuild the router post-seeding so TelegramChannel is included.
    let router =
        ah_rest_server::build_initial_channel_router_from_store(state.channel_store.as_ref()).await;
    state.channel_router = router;

    // Sanity check: the channel store now has exactly one telegram row
    // with the expected chat_id.
    {
        let listed = state
            .channel_store
            .list(&ah_local_db::TenantContext::default())
            .await
            .expect("list channels");
        assert_eq!(
            listed.len(),
            1,
            "expected one seeded channel, got {listed:?}"
        );
        assert_eq!(
            listed[0].record.channel_type, "telegram",
            "seeded channel must be of type telegram"
        );
        assert_eq!(
            listed[0].record.chat_id.as_deref(),
            Some(CHAT_ID.to_string().as_str()),
            "chat_id mismatch in seeded row"
        );
    }

    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let scenario_path = manifest_dir.join(TELEGRAM_CHAT_SCENARIO);
    assert!(
        scenario_path.exists(),
        "missing scenario file: {}",
        scenario_path.display()
    );
    let handler = MockAgentScenarioHandler::new(scenario_path);

    let server = Server::with_state(config, state)
        .await
        .expect("server")
        .with_chat_handler(handler);
    let bound = server.bind().await.expect("bind");
    let serve_handle = tokio::spawn(async move {
        let _ = bound.serve().await;
    });

    // ---- Drive the loop and assert ----
    let send_req = match wait_for_send(&telegram_mock, Duration::from_secs(15)).await {
        Some(req) => req,
        None => {
            let received = telegram_mock.received_requests().await.unwrap_or_default();
            let summary: Vec<String> = received
                .iter()
                .map(|r| format!("{} {}", r.method.as_str(), r.url.path()))
                .collect();
            panic!(
                "Telegram sendMessage never invoked; wiremock saw {} request(s): {summary:?}",
                received.len()
            );
        }
    };

    let body: serde_json::Value =
        serde_json::from_slice(&send_req.body).expect("Telegram sendMessage body should be JSON");
    assert_eq!(
        body["chat_id"].as_str().unwrap_or_default(),
        CHAT_ID.to_string(),
        "outbound chat_id must match the registered chat"
    );
    let text = body["text"].as_str().unwrap_or_default();
    assert!(
        text.contains("ack from the mock agent"),
        "outbound text should contain the scenario-scripted reply, got: {text}"
    );
    assert_eq!(
        body["reply_to_message_id"].as_i64(),
        Some(INBOUND_MESSAGE_ID),
        "outbound must thread off the inbound message_id"
    );

    serve_handle.abort();
    drop(telegram_mock);

    // Cleanup env var.
    unsafe {
        std::env::remove_var("AH_TELEGRAM_BASE_URL");
    }
}
