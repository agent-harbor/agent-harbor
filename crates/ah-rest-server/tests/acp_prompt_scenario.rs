// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use std::{path::PathBuf, sync::Arc, time::Duration};

use ah_core::task_manager_wire::{CommandChunkPayload, TaskManagerMessage};
use ah_rest_server::{
    Server, ServerConfig, config::AcpConfig, fleet_assignment::DynamicHostRegistry,
    models::InMemorySessionStore, state::AppState,
};
use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use common::acp::spawn_acp_server_with_scenario;
use common::test_controller::TestTaskController;
use futures::{SinkExt, StreamExt};
use serde_json::{Value, json};
use serial_test::serial;
use tokio::task::JoinHandle;
use tokio_tungstenite::tungstenite::Message as WsMessage;

mod common;

/// Verifies prompt scenario streams running, log, and completed events.
#[tokio::test]
#[serial(acp_prompt_scenario)]
async fn acp_prompt_scenario_streams_events() {
    let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/scenarios/session/prompt_turn_basic.yaml");
    let (acp_url, handle) = spawn_acp_server_with_scenario(fixture).await;

    let (mut socket, _) =
        tokio_tungstenite::connect_async(common::acp::acp_request_with_api_key(&acp_url))
            .await
            .expect("connect");

    socket
        .send(WsMessage::Text(
            json!({"id":1,"method":"initialize","params":{"protocolVersion":"1.0"}}).to_string(),
        ))
        .await
        .expect("init");
    let _ = socket.next().await;

    socket
        .send(WsMessage::Text(
            json!({
                "id":2,
                "method":"session/new",
                "params":{
                    "prompt":"prompt_turn_basic",
                    "agent":"sonnet"
                }
            })
            .to_string(),
        ))
        .await
        .expect("session/new");
    let created = socket.next().await.expect("created frame").expect("frame");
    let session_id = if let WsMessage::Text(text) = created {
        let value: Value = serde_json::from_str(&text).expect("json");
        value.pointer("/result/sessionId").and_then(|v| v.as_str()).unwrap().to_string()
    } else {
        panic!("unexpected frame");
    };

    // send a prompt to trigger log streaming even if playback finishes quickly
    socket
        .send(WsMessage::Text(
            json!({
                "id":3,
                "method":"session/prompt",
                "params": { "sessionId": session_id, "message": "hello scenario" }
            })
            .to_string(),
        ))
        .await
        .expect("prompt send");
    let _ = socket.next().await; // prompt ack

    let mut saw_running = false;
    let mut saw_log = false;
    let mut saw_completed = false;

    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while tokio::time::Instant::now() < deadline {
        if let Some(msg) = socket.next().await {
            let msg = match msg {
                Ok(m) => m,
                Err(_) => break,
            };
            if let WsMessage::Text(text) = msg {
                let value: Value = serde_json::from_str(&text).expect("json");
                if value.get("method").and_then(|v| v.as_str()) == Some("session/update") {
                    if let Some(sid) = value.pointer("/params/sessionId").and_then(|v| v.as_str()) {
                        assert_eq!(sid, session_id);
                    }
                    if let Some(event_type) =
                        value.pointer("/params/event/type").and_then(|v| v.as_str())
                    {
                        match event_type {
                            "status" => {
                                if value.pointer("/params/event/status").and_then(|v| v.as_str())
                                    == Some("running")
                                {
                                    saw_running = true;
                                }
                                if value.pointer("/params/event/status").and_then(|v| v.as_str())
                                    == Some("completed")
                                {
                                    saw_completed = true;
                                }
                            }
                            "log" => saw_log = true,
                            _ => {}
                        }
                    }
                }
            }
        }
        if saw_running && saw_log && saw_completed {
            break;
        }
    }

    assert!(saw_running, "should stream running status");
    assert!(saw_log, "should stream log event");
    assert!(saw_completed, "should stream completed status");

    handle.abort();
}

/// Spawn a test server with a TestTaskController that supports PTY injection.
///
/// This is used by terminal tests that need to inject PTY data (stdout/stderr)
/// into the server and verify it arrives on the ACP WebSocket as session/update
/// events with terminal data. Scenario playback cannot produce terminal events
/// because they bypass the SessionEvent broadcast channel entirely.
async fn spawn_terminal_test_server(controller: TestTaskController) -> (String, JoinHandle<()>) {
    let acp_cfg = AcpConfig {
        enabled: true,
        bind_addr: "127.0.0.1:0".parse().expect("valid ACP bind addr"),
        ..AcpConfig::default()
    };
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().expect("valid REST bind addr"),
        api_key: Some("secret".into()),
        acp: acp_cfg,
        ..ServerConfig::default()
    };

    let db = Arc::new(ah_local_db::Database::open_in_memory().await.expect("db"));
    let session_store = Arc::new(InMemorySessionStore::new());
    let cipher = Arc::new(ah_bot_manager::TokenCipher::generate());
    let data_key_manager = Arc::new(ah_bot_manager::TenantDataKeyManager::new(
        Arc::clone(&db),
        Arc::clone(&cipher),
    ));
    let channel_store: Arc<dyn ah_bot_manager::ChannelStore> = Arc::new(
        ah_bot_manager::DbChannelStore::new(Arc::clone(&db), Arc::clone(&data_key_manager)),
    );
    let m2_state_for_test =
        ah_rest_server::dependencies::build_default_telegram_m2_state(Arc::clone(&db));
    let chat_room_bindings_for_test =
        ah_rest_server::dependencies::build_default_chat_room_binding_store(Arc::clone(&db));
    let app_state = AppState {
        watch_limits: Default::default(),
        context_asks: Default::default(),
        account_switches: Default::default(),
        marketplace_catalog: ah_rest_server::state::MarketplaceCatalogState::new().into(),
        credentials: None,
        chat_history_keys: ah_rest_server::state::unconfigured_chat_history_keys(),
        session_index: Default::default(),
        db: Arc::clone(&db),
        background_db: Arc::clone(&db),
        badge_service_pool: None,
        config: config.clone(),
        session_store: session_store.clone(),
        background_session_store: session_store.clone(),
        agentharborfs_snapshots: Arc::new(
            ah_rest_server::agentharborfs_snapshots::AgentHarborFsSnapshotService::new(),
        ),
        task_controller: Some(Arc::new(controller.clone())),
        agent_catalog: Arc::new(ah_core::agent_catalog::RemoteAgentCatalog::default_catalog()),
        mock_control_state: None,
        starting_point_provider: None,
        starting_point_ownership: Arc::new(
            ah_rest_server::state::StartingPointOwnershipRegistry::new(),
        ),
        branch_maintenance_service: None,
        branch_maintenance_tracked_refs: Arc::new(Vec::new()),
        branch_maintenance_shutdown_tx: Arc::new(std::sync::Mutex::new(None)),
        host_registry: Arc::new(DynamicHostRegistry::with_standard_hosts()),
        enrollment_service: None,
        sandbox_host_capacity: Arc::new(
            ah_rest_server::sandbox_defaults::SystemSandboxHostCapacityProvider,
        ),
        server_port: None,
        ahr_event_writers: None,
        tray_metrics: None,
        fleet_balance: None,
        fleet_remedy_events: Default::default(),
        multi_server_tray: None,
        servers_catalog_observer: None,
        task_context_files: std::sync::Arc::new(
            ah_rest_server::state::TaskContextFileRegistry::new(),
        ),
        pdf_renderer: None,
        browser_hosts: None,
        direct_sessions: Default::default(),
        handoff_hosts: Default::default(),
        onboarding: None,
        sdk_tokens: Arc::new(ah_rest_server::sdk_auth::SdkTokenIssuer::new_ephemeral()),
        session_listener: Default::default(),
        session_exporters: Default::default(),
        ui_auth: Default::default(),
        data_access: Default::default(),
        person_credentials: Default::default(),
        approval_front_end_challenges: Default::default(),
        approval_surface_hosts: Default::default(),
        editor_windows: Arc::new(ah_rest_server::state::EditorWindowRegistry::new()),
        workspace_events: Default::default(),
        side_effects: Default::default(),
        cache_warmth: Default::default(),
        proxy_usage: Default::default(),
        plan_worth: Default::default(),
        reconnect_window: Default::default(),
        checkpoint_liveness: Default::default(),
        upgrade_marks: Default::default(),
        inbox: Default::default(),
        voice_always_on: Arc::new(ah_rest_server::state::VoiceAlwaysOnStore::new()),
        voice_calls: Arc::new(ah_rest_server::state::VoiceCallStore::new()),
        voice_endpoints: std::sync::Arc::new(
            ah_rest_server::voice_endpoints::VoiceEndpoints::default(),
        ),
        voice_rings: ah_rest_server::voice_engine::VoiceCalls::new(
            &ah_rest_server::config::VoiceCallServerConfig::default(),
        ),
        manager_thinking_assistants: Arc::new(
            ah_rest_server::state::ManagerThinkingAssistantStore::new(),
        ),
        hosted_platform: Arc::new(ah_rest_server::state::HostedPlatformStore::new()),
        channel_router: Arc::new(ah_core::communication::ChannelRouter::cli_only()),
        channel_store: Arc::clone(&channel_store),
        background_channel_store: channel_store,
        data_key_manager,

        platform_telegram_client: m2_state_for_test.0.clone(),

        chat_bindings: m2_state_for_test.1.clone(),
        background_chat_bindings: m2_state_for_test.1.clone(),
        chat_room_bindings: chat_room_bindings_for_test.clone(),
        background_chat_room_bindings: chat_room_bindings_for_test.clone(),
        chat_workspace_access: None,
        chat_workspace_list: None,
        chat_picker_state: ah_rest_server::channel_inbound::PickerState::new(),
        chat_attention_classifier: None,
        chat_rbac_policy: Some(
            ah_rest_server::dependencies::build_default_chat_rbac_policy(Arc::clone(&db)),
        ),
        chat_rbac_store: ah_rest_server::dependencies::build_default_chat_rbac_store(Arc::clone(
            &db,
        )),
        chat_roles_lookup: None,

        start_token_signer: m2_state_for_test.2.clone(),

        start_token_seen: m2_state_for_test.3.clone(),

        webhook_inboxes: std::sync::Arc::new(ah_bot_manager::WebhookInboxRegistry::new()),
        telegram_api_per_row: None,
        channel_change_notifier: std::sync::Arc::new(ah_bot_manager::LocalBroadcast::new()),
        chat_org_installs: std::sync::Arc::new(ah_bot_manager::ChatOrgInstallStore::new(
            Arc::clone(&db),
        )),
        slack_dispatcher: None,
        slack_api_per_row: None,
        chat_project_bindings: std::sync::Arc::new(ah_bot_manager::ChatProjectBindingStore::new(
            Arc::clone(&db),
        )),
        chat_webhook_deliveries: std::sync::Arc::new(
            ah_bot_manager::ChatWebhookDeliveryStore::new(Arc::clone(&db)),
        ),
        github_dispatcher: None,
        github_api_per_row: None,
        github_api_client: None,
        github_limiter_registry: std::sync::Arc::new(ah_bot_manager::GitHubLimiterRegistry::new(
            ah_bot_manager::DEFAULT_PER_INSTALL_CONCURRENCY,
        )),
        github_pause_state: std::sync::Arc::new(ah_bot_manager::GitHubPauseState::new()),
        gitlab_dispatcher: None,
        gitlab_api_per_row: None,
        gitlab_api_client: None,
        gitlab_install_states: ah_rest_server::handlers::gitlab_oauth::GitLabInstallStateStore::new(
        ),
        gitlab_refresh_locks: std::sync::Arc::new(
            ah_rest_server::gitlab_inbound::GitLabRefreshLocks::new(),
        ),
        gitlab_reauth_queue: std::sync::Arc::new(
            ah_rest_server::gitlab_inbound::GitLabReauthQueue::new(),
        ),
        linear_dispatcher: None,
        linear_api_per_row: None,
        linear_api_client: None,
        linear_install_states: ah_rest_server::handlers::linear_oauth::LinearInstallStateStore::new(
        ),
        github_install_states: ah_rest_server::handlers::github_oauth::GithubInstallStateStore::new(
        ),
        slack_install_states: ah_rest_server::handlers::slack_oauth::SlackInstallStateStore::new(),
        linear_complexity_tracker: std::sync::Arc::new(
            ah_bot_manager::LinearComplexityTracker::new(),
        ),
        linear_throttle_queue: std::sync::Arc::new(ah_bot_manager::LinearThrottleQueue::new()),
        linear_refresh_locks: std::sync::Arc::new(
            ah_rest_server::linear_inbound::LinearRefreshLocks::new(),
        ),
        email_dispatcher: None,
        email_api_per_row: None,
        email_quarantine: std::sync::Arc::new(ah_rest_server::email_inbound::QuarantineStore::new()),
        inbound_email: std::sync::Arc::new(
            ah_rest_server::inbound_email::InboundEmailApi::unconfigured(),
        ),
        inbound_login_mailboxes: std::sync::Arc::new(
            ah_credentials::login_mailboxes::LoginMailboxes::with_process_key(
                std::sync::Arc::clone(&db),
            ),
        ),
        email_supervisor: None,
        whatsapp_dispatcher: None,
        whatsapp_api_per_row: None,
        whatsapp_session_tracker: std::sync::Arc::new(ah_bot_manager::SessionWindowTracker::new()),
        whatsapp_rate_limit: std::sync::Arc::new(ah_bot_manager::WhatsAppRateLimitState::new()),
        whatsapp_metrics: std::sync::Arc::new(
            ah_rest_server::whatsapp_inbound::WhatsAppMetricsRegistry::new(),
        ),
        irc_dispatcher: None,
        irc_supervisor: None,
        irc_api_client: None,
        irc_flood_limiter: None,
        zulip_dispatcher: None,
        zulip_api_per_row: None,
        zulip_supervisor: None,
        matrix_dispatcher: None,
        matrix_api_per_row: None,
        matrix_sync_worker: None,
        notification_routes: None,
        notification_sinks: ah_notification_routing::SinkRegistry::new(),
        notification_resolver: None,
        notification_webpush: None,
        notification_screens: Default::default(),
        notification_screen_hub: Default::default(),
        notification_awaiters: std::sync::Arc::new(
            ah_notification_routing::PendingAwaitRegistry::new(),
        ),
        ampa_manifest_store: ah_ampa_placement::ManifestStore::new(),
        delegated_agent_session_runtime: None,
        // M14/M15 test default: no presence ticker, no executor router.
        executor_presence: std::sync::Arc::new(
            ah_rest_server::executor_presence::ExecutorPresenceRegistry::new(
                ah_rest_server::executor_presence::PresenceConfig::tight_for_tests(),
            ),
        ),
        executor_session_router: None,
        executor_activator: ah_rest_server::service_activator::null_activator(),
        executor_activation_wait: std::time::Duration::from_millis(500),
        delegated_agent_outbound_transport: None,
        delegated_agent_outbound_audit_writer: None,
        cost_budget_notifier: None,
        suggestion_notifier: None,
        share_meter: None,
        grantee_sso_gate: None,
        switch_os: None,
        scheduled_tasks_wakeup_tx: None,
        practice_resources: Default::default(),
        scheduled_tasks_clock: std::sync::Arc::new(ah_scheduled_tasks_runtime::SystemClock::new()),
        scheduled_tasks_shutdown_tx: std::sync::Arc::new(std::sync::Mutex::new(None)),
        vm_session_launcher: ah_rest_server::vm_session_launcher::unconfigured_launcher(),
        sandbox_jobs: Default::default(),
        cloud_capture: Default::default(),
        ask_service: ah_rest_server::ask_service::unconfigured_ask_service(),
        ask_accounting: std::sync::Arc::new(ah_rest_server::ask_service::AskAccounting::default()),
        graph_admission: std::sync::Arc::new(ah_rest_server::task_graph::AlwaysFunded),
        placements: std::sync::Arc::new(ah_rest_server::placement::PlacementRegistry::new()),
        active_vm_session_launches: std::sync::Arc::new(tokio::sync::Mutex::new(
            std::collections::HashMap::new(),
        )),
        admission: None,
        safety_controller: None,
        sudo_approvals: ah_rest_server::sudo_approvals::SudoApprovalBridge::new(),
        domain_approvals: ah_rest_server::domain_approvals::DomainApprovalBridge::new(),
        grantee_resolver: std::sync::Arc::new(
            ah_rest_server::grantee_resolver::StubGranteeResolver::owner(),
        ),
        // The server's registry: the step and the connector capabilities.
        capability_registry: std::sync::Arc::new(
            ah_rest_server::handlers::connector_catalog::load_capability_registry()
                .await
                .expect("the capability registry"),
        ),
        daemon_channels: Default::default(),
        session_presence: Default::default(),
        canvas_replay: Default::default(),
    };

    let server = Server::with_state(config, app_state).await.expect("server");
    let acp_addr = server.acp_bind_addr().expect("ACP gateway should bind");
    let handle = tokio::spawn(async move {
        server.run().await.expect("server run");
    });

    (format!("ws://{}/acp/v1/connect", acp_addr), handle)
}

/// Read a specific JSON-RPC response by id from the WebSocket.
async fn read_response(
    socket: &mut tokio_tungstenite::WebSocketStream<
        tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
    >,
    target_id: i64,
) -> Value {
    while let Some(msg) = socket.next().await {
        let msg = msg.expect("ws frame");
        if let WsMessage::Text(text) = msg {
            let value: Value = serde_json::from_str(&text).expect("json");
            if value.get("id").and_then(|v| v.as_i64()) == Some(target_id) {
                return value;
            }
        }
    }
    panic!("response with id {} not received", target_id);
}

/// Verifies terminal-only streaming of stdout and stderr data via PTY injection.
///
/// Terminal events bypass the SessionEvent broadcast channel entirely and flow
/// through the TaskController PTY subscription path. This test uses
/// TestTaskController to inject PTY backlog (stdout "ABC" and stderr "DEFG"),
/// then issues _ah/terminal/follow to subscribe, and verifies the data arrives
/// as session/update events. Finally it sends _ah/terminal/detach to clean up.
#[tokio::test]
#[serial(acp_prompt_scenario)]
async fn acp_terminal_only_scenario() {
    let controller = TestTaskController::new();
    let (acp_url, handle) = spawn_terminal_test_server(controller.clone()).await;

    let (mut socket, _) =
        tokio_tungstenite::connect_async(common::acp::acp_request_with_api_key(&acp_url))
            .await
            .expect("connect");

    // Step 1: initialize
    socket
        .send(WsMessage::Text(
            json!({"id":1,"method":"initialize","params":{"protocolVersion":"1.0"}}).to_string(),
        ))
        .await
        .expect("init");
    read_response(&mut socket, 1).await;

    // Step 2: session/new
    socket
        .send(WsMessage::Text(
            json!({
                "id":2,
                "method":"session/new",
                "params":{
                    "prompt":"pty only run",
                    "agent":"sonnet"
                }
            })
            .to_string(),
        ))
        .await
        .expect("session/new");
    let created = read_response(&mut socket, 2).await;
    let session_id = created
        .pointer("/result/sessionId")
        .and_then(|v| v.as_str())
        .unwrap()
        .to_string();

    // Seed backlog PTY data before follow is requested.
    // stdout "ABC" via PtyData, stderr "DEFG" via CommandChunk with stream=1.
    controller.push(&session_id, TaskManagerMessage::PtyData(b"ABC".to_vec())).await;
    controller
        .push(
            &session_id,
            TaskManagerMessage::CommandChunk(CommandChunkPayload {
                execution_id: b"exec-pty".to_vec(),
                stream: 1, // stderr
                data: b"DEFG".to_vec(),
            }),
        )
        .await;

    // Step 3: _ah/terminal/follow to subscribe to PTY stream (replays backlog)
    socket
        .send(WsMessage::Text(
            json!({
                "id": 3,
                "method": "_ah/terminal/follow",
                "params": {
                    "sessionId": session_id,
                    "executionId": "exec-pty",
                    "command": "echo test"
                }
            })
            .to_string(),
        ))
        .await
        .expect("terminal/follow");

    let mut saw_stdout = false;
    let mut saw_stderr = false;
    let mut saw_follow_response = false;

    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while tokio::time::Instant::now() < deadline
        && !(saw_stdout && saw_stderr && saw_follow_response)
    {
        let msg = tokio::time::timeout(Duration::from_secs(3), socket.next()).await;
        match msg {
            Err(_) => break,
            Ok(None) => break,
            Ok(Some(Err(_))) => break,
            Ok(Some(Ok(WsMessage::Text(text)))) => {
                let value: Value = serde_json::from_str(&text).expect("json");

                // Capture the follow response (id=3)
                if value.get("id").and_then(|v| v.as_i64()) == Some(3) {
                    saw_follow_response = true;
                    continue;
                }

                // Check session/update notifications with terminal data
                if value.get("method").and_then(|v| v.as_str()) != Some("session/update") {
                    continue;
                }
                let Some(event) = value.pointer("/params/event") else {
                    continue;
                };
                let Some(data) = event.get("data").and_then(|v| v.as_str()) else {
                    continue;
                };
                let stream = event.get("stream").and_then(|v| v.as_str());
                let bytes = B64.decode(data).expect("base64 decode");

                if stream == Some("stdout") && bytes == b"ABC" {
                    saw_stdout = true;
                }
                if stream == Some("stderr") && bytes == b"DEFG" {
                    saw_stderr = true;
                }
            }
            _ => {}
        }
    }

    assert!(saw_follow_response, "should receive follow response");
    assert!(saw_stdout, "should stream stdout data (ABC)");
    assert!(saw_stderr, "should stream stderr data (DEFG)");

    // Step 4: _ah/terminal/detach
    socket
        .send(WsMessage::Text(
            json!({
                "id": 4,
                "method": "_ah/terminal/detach",
                "params": {
                    "sessionId": session_id,
                    "executionId": "exec-pty"
                }
            })
            .to_string(),
        ))
        .await
        .expect("terminal/detach");

    // Verify detach response
    let mut saw_detach_response = false;
    let mut saw_detach_update = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while tokio::time::Instant::now() < deadline && !(saw_detach_response && saw_detach_update) {
        if let Some(msg) = socket.next().await {
            let msg = match msg {
                Ok(m) => m,
                Err(_) => break,
            };
            if let WsMessage::Text(text) = msg {
                let val: Value = serde_json::from_str(&text).expect("json");
                if val.get("id").and_then(|v| v.as_i64()) == Some(4) {
                    assert_eq!(
                        val.pointer("/result/detached").and_then(|v| v.as_bool()),
                        Some(true)
                    );
                    saw_detach_response = true;
                }
                if val.pointer("/params/event/type").and_then(|v| v.as_str())
                    == Some("terminal_detach")
                {
                    saw_detach_update = true;
                }
            }
        }
    }

    assert!(saw_detach_response, "should receive detach response");
    assert!(
        saw_detach_update,
        "should receive detach update notification"
    );

    handle.abort();
}
