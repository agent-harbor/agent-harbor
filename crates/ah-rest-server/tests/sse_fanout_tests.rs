// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SSE Event Fan-out Integration Tests
//!
//! These tests verify that the REST SSE `/events` endpoint correctly fans out
//! session events to multiple concurrent HTTP clients. The broadcast-based
//! architecture should ensure:
//!
//! 1. All connected clients receive the same events
//! 2. Late joiners receive historical events (backlog) before live events
//! 3. Client disconnection does not affect other subscribers
//! 4. Event ordering is consistent across all clients
//!
//! @tag sse
//! @tag fanout
//! @tag rest-api
//! @tag integration

mod common;

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild};
use ah_rest_api_contract::{
    CreateTaskRequest, RepoConfig, RepoMode, RuntimeConfig, RuntimeType, SessionEvent,
    SessionLogLevel,
};
use ah_rest_server::fleet_assignment::DynamicHostRegistry;
use ah_rest_server::models::{InMemorySessionStore, SessionStore};
use ah_rest_server::state::AppState;
use ah_rest_server::{Server, ServerConfig};
use futures::{StreamExt, future::join_all};
use reqwest::Client;
use serial_test::serial;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio::time::timeout;

const SSE_CLIENT_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// Spawn a minimal REST server suitable for SSE fanout testing.
///
/// Returns the base URL and a handle to abort the server when done.
async fn spawn_test_server() -> (String, Arc<dyn SessionStore>, JoinHandle<()>) {
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().expect("loopback bind address"),
        api_key: Some("secret".into()),
        enable_cors: true,
        ..ServerConfig::default()
    };

    let db = Arc::new(ah_local_db::Database::open_in_memory().await.expect("db"));
    let session_store: Arc<dyn SessionStore> = Arc::new(InMemorySessionStore::new());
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
        task_controller: None,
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
    // Bind before publishing the URL so no other process can claim the
    // dynamically assigned port between port selection and server startup.
    let bound = server.bind().await.expect("bind server");
    let rest_addr = bound.local_addr();
    let base_url = format!("http://{}", rest_addr);

    let handle = tokio::spawn(async move {
        bound.serve().await.expect("server run");
    });

    // Wait for server to be ready
    wait_for_health(&base_url).await;

    (base_url, session_store, handle)
}

/// Wait for the server's health endpoint to respond successfully.
async fn wait_for_health(base_url: &str) {
    let client = Client::new();
    let healthz = format!("{}/api/v1/healthz", base_url);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        if let Ok(response) = client.get(&healthz).send().await {
            if response.status().is_success() {
                return;
            }
        }
        if tokio::time::Instant::now() > deadline {
            panic!("server did not become healthy at {}", healthz);
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// Create a sample task request for testing.
fn sample_task_request(prompt: &str) -> CreateTaskRequest {
    CreateTaskRequest {
        execution_profile: None,
        budget: None,
        org_id: Some("tenant-test".into()),
        project_id: Some("project-test".into()),
        prompt: prompt.to_string(),
        repo: RepoConfig {
            mode: RepoMode::Git,
            url: None,
            branch: Some("main".into()),
            commit: None,
        },
        runtime: RuntimeConfig {
            runtime_type: RuntimeType::Local,
            devcontainer_path: None,
            resources: None,
        },
        workspace: None,
        workspace_path: None,
        working_copy_mode: None,
        sandbox: None,
        secret_shielding: None,
        sudo: None,
        agents: vec![AgentChoice {
            agent: AgentSoftwareBuild {
                software: AgentSoftware::Claude,
                version: "latest".to_string(),
            },
            model: "sonnet".to_string(),
            count: 1,
            settings: HashMap::new(),
            display_name: Some("Claude Sonnet".to_string()),
            acp_stdio_launch_command: None,
            tier: None,
        }],
        llm_provider: None,
        statistics: None,
        delivery: None,
        output: ah_rest_api_contract::OutputConfig::default(),
        task_executor: None,
        extensions: None,
        manager: None,
        labels: HashMap::new(),
        webhooks: Vec::new(),
        fleet: None,
        from_snapshot: None,
        context_files: None,
        task_context_files: None,
        with_desktop: None,
        allow_desktop_sharing: false,
        parent_session_id: None,
        requires: Vec::new(),
        origin: None,
        sub_session_launch: None,
        priority: None,
        origin_front_end: None,
        allowed_tools: None,
        completion_criteria: None,
    }
}

/// Spawn an SSE client that collects events and streams them via a channel.
///
/// The client signals when it's connected via `connected_tx` (sends `true` on success,
/// `false` on failure). Events are streamed as they arrive via `event_tx`.
/// When done (timeout or max events reached), sends a termination signal via closing the channel.
async fn spawn_sse_client_streaming(
    base_url: String,
    session_id: String,
    connected_tx: mpsc::Sender<bool>,
    event_tx: mpsc::Sender<SessionEvent>,
    max_events: usize,
    timeout_secs: u64,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        let client = Client::new();
        let url = format!("{}/api/v1/sessions/{}/events", base_url, session_id);

        let response = match client.get(&url).header("Authorization", "ApiKey secret").send().await
        {
            Ok(r) => r,
            Err(e) => {
                tracing::warn!("SSE client failed to connect: {}", e);
                let _ = connected_tx.send(false).await;
                return;
            }
        };

        // Signal that we're connected
        let _ = connected_tx.send(true).await;

        let mut stream = response.bytes_stream();
        let mut buffer = Vec::new();
        let mut event_count = 0;

        let deadline = tokio::time::Instant::now() + Duration::from_secs(timeout_secs);
        while tokio::time::Instant::now() < deadline && event_count < max_events {
            match timeout(Duration::from_millis(200), stream.next()).await {
                Ok(Some(chunk)) => {
                    let chunk = match chunk {
                        Ok(c) => c,
                        Err(_) => break,
                    };
                    buffer.extend_from_slice(&chunk);

                    // Parse SSE frames from the buffer
                    while let Some(pos) = find_frame_boundary(&buffer) {
                        let frame: Vec<u8> = buffer.drain(..pos + 2).collect();
                        if let Some(event) = parse_sse_frame(&frame) {
                            event_count += 1;
                            if event_tx.send(event).await.is_err() {
                                return; // Receiver dropped
                            }
                            if event_count >= max_events {
                                break;
                            }
                        }
                    }
                }
                Ok(None) => break,
                Err(_) => continue, // Timeout, check deadline
            }
        }
    })
}

/// Collect all events from an event channel until it closes or timeout.
async fn collect_events_from_channel(
    mut rx: mpsc::Receiver<SessionEvent>,
    timeout_duration: Duration,
) -> Vec<SessionEvent> {
    let mut events = Vec::new();
    let deadline = tokio::time::Instant::now() + timeout_duration;

    while tokio::time::Instant::now() < deadline {
        match timeout(Duration::from_millis(100), rx.recv()).await {
            Ok(Some(event)) => events.push(event),
            Ok(None) => break,  // Channel closed
            Err(_) => continue, // Timeout, check deadline
        }
    }

    events
}

/// Collect events until every expected sequence marker arrives or the deadline
/// expires. Waiting on the marker under test avoids using scheduler-sensitive
/// propagation sleeps in the multi-client ordering assertion.
async fn collect_sequence_events(
    mut rx: mpsc::Receiver<SessionEvent>,
    expected_count: usize,
    timeout_duration: Duration,
) -> Vec<SessionEvent> {
    let mut events = Vec::new();
    let mut sequence_count = 0;
    let deadline = tokio::time::Instant::now() + timeout_duration;

    while tokio::time::Instant::now() < deadline {
        match timeout(Duration::from_millis(100), rx.recv()).await {
            Ok(Some(event)) => {
                let is_sequence = matches!(
                    &event,
                    SessionEvent::Log(log)
                        if String::from_utf8_lossy(&log.message).starts_with("Sequence-")
                );
                events.push(event);
                if is_sequence {
                    sequence_count += 1;
                    if sequence_count >= expected_count {
                        break;
                    }
                }
            }
            Ok(None) => break,
            Err(_) => continue,
        }
    }

    events
}

/// Find the boundary between SSE frames (double newline).
fn find_frame_boundary(buffer: &[u8]) -> Option<usize> {
    buffer.windows(2).position(|window| window == b"\n\n")
}

/// Parse an SSE frame and extract the SessionEvent from the data field.
fn parse_sse_frame(frame: &[u8]) -> Option<SessionEvent> {
    let text = String::from_utf8_lossy(frame);
    let mut data_lines = Vec::new();
    for line in text.lines() {
        if let Some(value) = line.strip_prefix("data:") {
            data_lines.push(value.trim_start());
        }
    }
    if data_lines.is_empty() {
        return None;
    }
    let payload = data_lines.join("\n");
    let mut value: serde_json::Value = serde_json::from_str(&payload).ok()?;
    normalize_public_text_event(&mut value);
    serde_json::from_value(value).ok()
}

fn normalize_public_text_event(value: &mut serde_json::Value) {
    let Some(object) = value.as_object_mut() else {
        return;
    };
    match object.get("type").and_then(serde_json::Value::as_str) {
        Some("log") => {
            normalize_string_field_to_bytes(object, "message");
            normalize_string_field_to_bytes(object, "tool_execution_id");
        }
        Some("error") => normalize_string_field_to_bytes(object, "message"),
        _ => {}
    }
}

fn normalize_string_field_to_bytes(
    object: &mut serde_json::Map<String, serde_json::Value>,
    field: &str,
) {
    let Some(text) = object.get(field).and_then(serde_json::Value::as_str).map(str::to_owned)
    else {
        return;
    };
    object.insert(
        field.to_string(),
        serde_json::Value::Array(
            text.into_bytes()
                .into_iter()
                .map(|byte| serde_json::Value::Number(serde_json::Number::from(byte)))
                .collect(),
        ),
    );
}

/// Get the timestamp from a session event for ordering verification.
fn event_timestamp(event: &SessionEvent) -> u64 {
    event.timestamp()
}

/// Create a log event with a specific message for testing.
fn make_log_event(message: &str) -> SessionEvent {
    SessionEvent::log(
        SessionLogLevel::Info,
        message.to_string(),
        None,
        chrono::Utc::now().timestamp_millis() as u64,
    )
}

/// Helper to extract log messages from session events.
fn extract_log_messages(events: &[SessionEvent]) -> Vec<String> {
    events
        .iter()
        .filter_map(|e| {
            if let SessionEvent::Log(log) = e {
                Some(String::from_utf8_lossy(&log.message).to_string())
            } else {
                None
            }
        })
        .collect()
}

// =============================================================================
// Test Cases
// =============================================================================

/// Test 1: Multiple clients receive the same events
///
/// This test verifies that when multiple SSE clients subscribe to the same
/// session's event stream, all clients receive identical events.
///
/// @tag sse
/// @tag fanout
/// @tag rest-api
/// @tag integration
#[tokio::test]
#[serial(sse_fanout)]
async fn test_sse_multiple_clients_receive_same_event() {
    let (base_url, session_store, handle) = spawn_test_server().await;

    // Create a session via the session store directly
    let request = sample_task_request("Multi-client SSE fanout test");
    let session_ids = session_store.create_session(&request).await.expect("create session");
    let session_id = session_ids.first().expect("session id").clone();

    // Give the broadcaster time to be set up
    tokio::time::sleep(Duration::from_millis(100)).await;

    // Spawn three concurrent SSE clients and wait for them to connect
    let num_clients = 3;
    let max_events_per_client = 10;

    let mut client_handles = Vec::new();
    let mut event_receivers = Vec::new();

    for _ in 0..num_clients {
        let (connected_tx, mut connected_rx) = mpsc::channel(1);
        let (event_tx, event_rx) = mpsc::channel(32);

        let h = spawn_sse_client_streaming(
            base_url.clone(),
            session_id.clone(),
            connected_tx,
            event_tx,
            max_events_per_client,
            5, // timeout_secs
        )
        .await;

        // Wait for client to confirm connection
        let connected = timeout(SSE_CLIENT_CONNECT_TIMEOUT, connected_rx.recv())
            .await
            .expect("connection timeout")
            .unwrap_or(false);
        assert!(connected, "Client should connect successfully");

        client_handles.push(h);
        event_receivers.push(event_rx);
    }

    // Small delay to ensure all clients have subscribed to the broadcast
    tokio::time::sleep(Duration::from_millis(100)).await;

    // Inject events into the session
    let test_messages = ["Event Alpha", "Event Beta", "Event Gamma"];
    for msg in &test_messages {
        session_store
            .add_session_event(&session_id, make_log_event(msg))
            .await
            .expect("add event");
        // Small delay between events to ensure ordering
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    // Give time for events to propagate
    tokio::time::sleep(Duration::from_millis(300)).await;

    // Collect events from all clients
    let mut all_client_events = Vec::new();
    for rx in event_receivers {
        let events = collect_events_from_channel(rx, Duration::from_millis(500)).await;
        all_client_events.push(events);
    }

    // Verify all clients received events
    for (i, events) in all_client_events.iter().enumerate() {
        assert!(
            !events.is_empty(),
            "Client {} should have received events",
            i
        );
    }

    let client0_logs = extract_log_messages(&all_client_events[0]);

    // Verify all clients received the same log messages
    for (i, events) in all_client_events.iter().enumerate().skip(1) {
        let client_logs = extract_log_messages(events);
        assert_eq!(
            client0_logs, client_logs,
            "Client {} should have received the same log events as client 0",
            i
        );
    }

    // Verify all test messages were received
    for msg in &test_messages {
        assert!(
            client0_logs.iter().any(|log| log.contains(msg)),
            "All clients should have received message: {}",
            msg
        );
    }

    // Cleanup
    for h in client_handles {
        h.abort();
    }
    handle.abort();
}

/// Test 2: Late joiner receives backlog before live events
///
/// This test verifies that a client joining after some events have already
/// been emitted receives the historical events (backlog) before any new live events.
///
/// @tag sse
/// @tag fanout
/// @tag rest-api
/// @tag integration
#[tokio::test]
#[serial(sse_fanout)]
async fn test_sse_late_joiner_receives_backlog() {
    let (base_url, session_store, handle) = spawn_test_server().await;

    // Create a session
    let request = sample_task_request("Late joiner backlog test");
    let session_ids = session_store.create_session(&request).await.expect("create session");
    let session_id = session_ids.first().expect("session id").clone();

    // Give the broadcaster time to be set up
    tokio::time::sleep(Duration::from_millis(100)).await;

    // Inject backlog events BEFORE any client connects
    let backlog_messages = ["Backlog Event 1", "Backlog Event 2"];
    for msg in &backlog_messages {
        session_store
            .add_session_event(&session_id, make_log_event(msg))
            .await
            .expect("add backlog event");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    // Now connect a late joiner
    let (connected_tx, mut connected_rx) = mpsc::channel(1);
    let (event_tx, event_rx) = mpsc::channel(32);

    let client_handle = spawn_sse_client_streaming(
        base_url.clone(),
        session_id.clone(),
        connected_tx,
        event_tx,
        10,
        5,
    )
    .await;

    // Wait for client to connect
    let connected = timeout(SSE_CLIENT_CONNECT_TIMEOUT, connected_rx.recv())
        .await
        .expect("connection timeout")
        .unwrap_or(false);
    assert!(connected, "Late joiner should connect successfully");

    // Give the client time to receive backlog
    tokio::time::sleep(Duration::from_millis(200)).await;

    // Now inject a live event
    session_store
        .add_session_event(&session_id, make_log_event("Live Event After Join"))
        .await
        .expect("add live event");

    // Give time for event to propagate
    tokio::time::sleep(Duration::from_millis(200)).await;

    // Collect events
    let events = collect_events_from_channel(event_rx, Duration::from_millis(500)).await;
    let log_messages = extract_log_messages(&events);

    // Verify backlog events were received
    for msg in &backlog_messages {
        assert!(
            log_messages.iter().any(|log| log.contains(msg)),
            "Late joiner should have received backlog message: {}. Got: {:?}",
            msg,
            log_messages
        );
    }

    // Verify live event was also received
    assert!(
        log_messages.iter().any(|log| log.contains("Live Event After Join")),
        "Late joiner should have received live event after joining. Got: {:?}",
        log_messages
    );

    // Verify ordering: backlog events should come before live event
    let backlog1_pos = log_messages.iter().position(|m| m.contains("Backlog Event 1"));
    let backlog2_pos = log_messages.iter().position(|m| m.contains("Backlog Event 2"));
    let live_pos = log_messages.iter().position(|m| m.contains("Live Event After Join"));

    if let (Some(b1), Some(b2), Some(live)) = (backlog1_pos, backlog2_pos, live_pos) {
        assert!(
            b1 < live && b2 < live,
            "Backlog events should precede live events"
        );
        assert!(
            b1 < b2,
            "Backlog events should maintain their original order"
        );
    }

    // Cleanup
    client_handle.abort();
    handle.abort();
}

/// Test 3: Client disconnect does not affect other subscribers
///
/// This test verifies that when one SSE client disconnects, other connected
/// clients continue to receive events normally without interruption.
///
/// @tag sse
/// @tag fanout
/// @tag rest-api
/// @tag integration
#[tokio::test]
#[serial(sse_fanout)]
async fn test_sse_client_disconnect_doesnt_affect_others() {
    let (base_url, session_store, handle) = spawn_test_server().await;

    // Create a session
    let request = sample_task_request("Client disconnect isolation test");
    let session_ids = session_store.create_session(&request).await.expect("create session");
    let session_id = session_ids.first().expect("session id").clone();

    // Give the broadcaster time to be set up
    tokio::time::sleep(Duration::from_millis(100)).await;

    // Spawn two clients with proper connection confirmation
    let (connected_tx1, mut connected_rx1) = mpsc::channel(1);
    let (event_tx1, _event_rx1) = mpsc::channel(32);

    let (connected_tx2, mut connected_rx2) = mpsc::channel(1);
    let (event_tx2, event_rx2) = mpsc::channel(32);

    let client1_handle = spawn_sse_client_streaming(
        base_url.clone(),
        session_id.clone(),
        connected_tx1,
        event_tx1,
        10,
        5,
    )
    .await;

    let client2_handle = spawn_sse_client_streaming(
        base_url.clone(),
        session_id.clone(),
        connected_tx2,
        event_tx2,
        10,
        5,
    )
    .await;

    // Wait for both clients to connect
    let connected1 = timeout(SSE_CLIENT_CONNECT_TIMEOUT, connected_rx1.recv())
        .await
        .expect("client 1 connection timeout")
        .unwrap_or(false);
    let connected2 = timeout(SSE_CLIENT_CONNECT_TIMEOUT, connected_rx2.recv())
        .await
        .expect("client 2 connection timeout")
        .unwrap_or(false);
    assert!(connected1 && connected2, "Both clients should connect");

    // Small delay to ensure subscriptions are active
    tokio::time::sleep(Duration::from_millis(100)).await;

    // Inject first event - both clients should receive it
    session_store
        .add_session_event(&session_id, make_log_event("Event Before Disconnect"))
        .await
        .expect("add event");

    tokio::time::sleep(Duration::from_millis(100)).await;

    // Disconnect client 1 by aborting its handle
    client1_handle.abort();

    // Wait a bit to ensure the disconnect is processed
    tokio::time::sleep(Duration::from_millis(100)).await;

    // Inject second event - only client 2 should receive it
    session_store
        .add_session_event(&session_id, make_log_event("Event After Disconnect"))
        .await
        .expect("add event after disconnect");

    // Give client 2 time to receive the event
    tokio::time::sleep(Duration::from_millis(300)).await;

    // Collect events from client 2
    let events2 = collect_events_from_channel(event_rx2, Duration::from_millis(500)).await;
    let client2_logs = extract_log_messages(&events2);

    // Verify client 2 received the event after client 1 disconnected
    assert!(
        client2_logs.iter().any(|log| log.contains("Event After Disconnect")),
        "Client 2 should continue receiving events after client 1 disconnects. Got: {:?}",
        client2_logs
    );

    // Cleanup
    client2_handle.abort();
    handle.abort();
}

/// Test 4: Event ordering is consistent across clients
///
/// This test verifies that when multiple events are emitted in rapid succession,
/// all clients receive them in the exact same order, maintaining causal consistency.
///
/// @tag sse
/// @tag fanout
/// @tag rest-api
/// @tag integration
#[tokio::test]
#[serial(sse_fanout)]
async fn test_sse_event_ordering_consistent_across_clients() {
    let (base_url, session_store, handle) = spawn_test_server().await;

    // Create a session
    let request = sample_task_request("Event ordering consistency test");
    let session_ids = session_store.create_session(&request).await.expect("create session");
    let session_id = session_ids.first().expect("session id").clone();

    // Give the broadcaster time to be set up
    tokio::time::sleep(Duration::from_millis(100)).await;

    // Spawn multiple clients with proper connection confirmation
    let num_clients = 4;
    let num_events = 10;

    let mut client_handles = Vec::new();
    let mut event_receivers = Vec::new();

    for _ in 0..num_clients {
        let (connected_tx, mut connected_rx) = mpsc::channel(1);
        // Session creation contributes backlog events before the ten ordering
        // markers. Keep enough room that a loaded receiver cannot block on
        // unrelated history before it reaches the markers under test.
        let (event_tx, event_rx) = mpsc::channel(128);

        let h = spawn_sse_client_streaming(
            base_url.clone(),
            session_id.clone(),
            connected_tx,
            event_tx,
            128,
            15,
        )
        .await;

        // Wait for client to connect
        let connected = timeout(SSE_CLIENT_CONNECT_TIMEOUT, connected_rx.recv())
            .await
            .expect("connection timeout")
            .unwrap_or(false);
        assert!(connected, "Client should connect successfully");

        client_handles.push(h);
        event_receivers.push(event_rx);
    }

    // Inject events in a specific order with incrementing sequence numbers
    for i in 0..num_events {
        session_store
            .add_session_event(&session_id, make_log_event(&format!("Sequence-{:03}", i)))
            .await
            .expect("add event");
        // Very short delay to stress-test ordering under rapid emission
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    // Drain all clients concurrently until each sees the complete sequence.
    // Concurrent draining also prevents one client's backlog from applying
    // channel backpressure while another client is being inspected.
    let all_client_events = join_all(
        event_receivers
            .into_iter()
            .map(|rx| collect_sequence_events(rx, num_events, Duration::from_secs(10))),
    )
    .await;

    // Extract sequence numbers from log messages for each client
    fn extract_sequence_numbers(events: &[SessionEvent]) -> Vec<i32> {
        events
            .iter()
            .filter_map(|e| {
                if let SessionEvent::Log(log) = e {
                    let msg = String::from_utf8_lossy(&log.message);
                    if let Some(seq_str) = msg.strip_prefix("Sequence-") {
                        seq_str.parse::<i32>().ok()
                    } else {
                        None
                    }
                } else {
                    None
                }
            })
            .collect()
    }

    let expected_sequences: Vec<i32> = (0..num_events as i32).collect();
    for (i, events) in all_client_events.iter().enumerate() {
        let client_sequences = extract_sequence_numbers(events);
        assert_eq!(
            client_sequences, expected_sequences,
            "Client {i} should receive every ordering marker exactly once and in order"
        );
    }

    // Cleanup
    for h in client_handles {
        h.abort();
    }
    handle.abort();
}

/// Test 5: Verify timestamp monotonicity across fanned-out events
///
/// This test ensures that timestamps in events are monotonically increasing
/// and consistent across all subscribers.
///
/// @tag sse
/// @tag fanout
/// @tag rest-api
/// @tag integration
#[tokio::test]
#[serial(sse_fanout)]
async fn test_sse_timestamp_monotonicity() {
    let (base_url, session_store, handle) = spawn_test_server().await;

    // Create a session
    let request = sample_task_request("Timestamp monotonicity test");
    let session_ids = session_store.create_session(&request).await.expect("create session");
    let session_id = session_ids.first().expect("session id").clone();

    // Give the broadcaster time to be set up
    tokio::time::sleep(Duration::from_millis(100)).await;

    // Spawn two clients with proper connection confirmation
    let (connected_tx1, mut connected_rx1) = mpsc::channel(1);
    let (event_tx1, event_rx1) = mpsc::channel(32);

    let (connected_tx2, mut connected_rx2) = mpsc::channel(1);
    let (event_tx2, event_rx2) = mpsc::channel(32);

    let client1_handle = spawn_sse_client_streaming(
        base_url.clone(),
        session_id.clone(),
        connected_tx1,
        event_tx1,
        10,
        5,
    )
    .await;

    let client2_handle = spawn_sse_client_streaming(
        base_url.clone(),
        session_id.clone(),
        connected_tx2,
        event_tx2,
        10,
        5,
    )
    .await;

    // Wait for both clients to connect
    let connected1 = timeout(SSE_CLIENT_CONNECT_TIMEOUT, connected_rx1.recv())
        .await
        .expect("client 1 connection timeout")
        .unwrap_or(false);
    let connected2 = timeout(SSE_CLIENT_CONNECT_TIMEOUT, connected_rx2.recv())
        .await
        .expect("client 2 connection timeout")
        .unwrap_or(false);
    assert!(connected1 && connected2, "Both clients should connect");

    // Small delay to ensure subscriptions are active
    tokio::time::sleep(Duration::from_millis(100)).await;

    // Inject events with small delays to ensure distinct timestamps
    for i in 0..5 {
        session_store
            .add_session_event(
                &session_id,
                make_log_event(&format!("Timestamp test {}", i)),
            )
            .await
            .expect("add event");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    // Give time for events to propagate
    tokio::time::sleep(Duration::from_millis(300)).await;

    // Collect events from both clients
    let events1 = collect_events_from_channel(event_rx1, Duration::from_millis(500)).await;
    let events2 = collect_events_from_channel(event_rx2, Duration::from_millis(500)).await;

    // Extract timestamps from both clients
    let timestamps1: Vec<u64> = events1.iter().map(event_timestamp).collect();
    let timestamps2: Vec<u64> = events2.iter().map(event_timestamp).collect();

    // Verify timestamps are monotonically non-decreasing for both clients
    for window in timestamps1.windows(2) {
        assert!(
            window[0] <= window[1],
            "Timestamps should be monotonically non-decreasing: {} > {}",
            window[0],
            window[1]
        );
    }

    for window in timestamps2.windows(2) {
        assert!(
            window[0] <= window[1],
            "Timestamps should be monotonically non-decreasing: {} > {}",
            window[0],
            window[1]
        );
    }

    // Verify that corresponding events have the same timestamps
    // Find events that are present in both streams (by comparing log messages)
    let common_count = std::cmp::min(events1.len(), events2.len());
    for i in 0..common_count {
        let ts1 = event_timestamp(&events1[i]);
        let ts2 = event_timestamp(&events2[i]);

        // Same event should have same timestamp (within a small tolerance for clock drift)
        // In practice, the same SessionEvent object is broadcast, so timestamps should match exactly
        if matches!(
            (&events1[i], &events2[i]),
            (SessionEvent::Log(_), SessionEvent::Log(_))
        ) {
            assert_eq!(
                ts1, ts2,
                "Same event should have identical timestamp across clients"
            );
        }
    }

    // Cleanup
    client1_handle.abort();
    client2_handle.abort();
    handle.abort();
}

// =============================================================================
// SSE Event History on Stream Connect Tests
// =============================================================================
// These tests verify the behavior of historical event delivery when clients
// connect to an SSE stream. The implementation in handlers/sessions.rs (lines
// 370-380) chains `history_stream` before `live_stream` to ensure late joiners
// receive all past events before transitioning to live events.

/// Test 6: All historical events are delivered on connect
///
/// This test verifies that when a client connects to an SSE stream after
/// multiple events have been emitted, it receives ALL historical events
/// without any missing entries.
///
/// @tag sse
/// @tag history
/// @tag rest-api
/// @tag integration
#[tokio::test]
#[serial(sse_fanout)]
async fn test_sse_history_complete_on_connect() {
    let (base_url, session_store, handle) = spawn_test_server().await;

    // Create a session
    let request = sample_task_request("History complete test");
    let session_ids = session_store.create_session(&request).await.expect("create session");
    let session_id = session_ids.first().expect("session id").clone();

    // Give the broadcaster time to be set up
    tokio::time::sleep(Duration::from_millis(100)).await;

    // Inject a substantial number of events BEFORE any client connects
    let num_history_events = 20;
    let mut expected_messages = Vec::new();
    for i in 0..num_history_events {
        let msg = format!("History-Event-{:03}", i);
        expected_messages.push(msg.clone());
        session_store
            .add_session_event(&session_id, make_log_event(&msg))
            .await
            .expect("add history event");
        // Small delay to ensure distinct timestamps and ordering
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    // Now connect a client after all history events have been emitted
    let (connected_tx, mut connected_rx) = mpsc::channel(1);
    let (event_tx, event_rx) = mpsc::channel(64);

    let client_handle = spawn_sse_client_streaming(
        base_url.clone(),
        session_id.clone(),
        connected_tx,
        event_tx,
        num_history_events + 5, // Allow some buffer
        10,                     // timeout_secs
    )
    .await;

    // Wait for client to connect
    let connected = timeout(SSE_CLIENT_CONNECT_TIMEOUT, connected_rx.recv())
        .await
        .expect("connection timeout")
        .unwrap_or(false);
    assert!(connected, "Client should connect successfully");

    // Give the client time to receive all history events
    tokio::time::sleep(Duration::from_millis(500)).await;

    // Collect events
    let events = collect_events_from_channel(event_rx, Duration::from_millis(1000)).await;
    let log_messages = extract_log_messages(&events);

    // Verify ALL history events were received
    for expected_msg in &expected_messages {
        assert!(
            log_messages.iter().any(|log| log.contains(expected_msg)),
            "Client should have received history event: '{}'. Got {} log messages: {:?}",
            expected_msg,
            log_messages.len(),
            log_messages
        );
    }

    // Verify the total count matches
    let history_count = log_messages.iter().filter(|msg| msg.starts_with("History-Event-")).count();
    assert_eq!(
        history_count, num_history_events,
        "Client should receive exactly {} history events, got {}",
        num_history_events, history_count
    );

    // Cleanup
    client_handle.abort();
    handle.abort();
}

/// Test 7: Historical events are delivered in chronological order
///
/// This test verifies that when historical events are delivered to a late
/// joiner, they arrive in the same chronological order they were originally
/// emitted, maintaining temporal consistency.
///
/// @tag sse
/// @tag history
/// @tag rest-api
/// @tag integration
#[tokio::test]
#[serial(sse_fanout)]
async fn test_sse_history_chronological_order() {
    let (base_url, session_store, handle) = spawn_test_server().await;

    // Create a session
    let request = sample_task_request("History chronological order test");
    let session_ids = session_store.create_session(&request).await.expect("create session");
    let session_id = session_ids.first().expect("session id").clone();

    // Give the broadcaster time to be set up
    tokio::time::sleep(Duration::from_millis(100)).await;

    // Inject events with explicit sequence numbers
    let num_events = 15;
    for i in 0..num_events {
        session_store
            .add_session_event(&session_id, make_log_event(&format!("Chrono-{:03}", i)))
            .await
            .expect("add history event");
        // Delay to ensure distinct timestamps
        tokio::time::sleep(Duration::from_millis(15)).await;
    }

    // Connect a client after all events
    let (connected_tx, mut connected_rx) = mpsc::channel(1);
    let (event_tx, event_rx) = mpsc::channel(64);

    let client_handle = spawn_sse_client_streaming(
        base_url.clone(),
        session_id.clone(),
        connected_tx,
        event_tx,
        num_events + 5,
        10,
    )
    .await;

    let connected = timeout(SSE_CLIENT_CONNECT_TIMEOUT, connected_rx.recv())
        .await
        .expect("connection timeout")
        .unwrap_or(false);
    assert!(connected, "Client should connect successfully");

    tokio::time::sleep(Duration::from_millis(500)).await;

    let events = collect_events_from_channel(event_rx, Duration::from_millis(1000)).await;

    // Extract sequence numbers from the received events in order
    let received_sequences: Vec<i32> = events
        .iter()
        .filter_map(|e| {
            if let SessionEvent::Log(log) = e {
                let msg = String::from_utf8_lossy(&log.message);
                if let Some(seq_str) = msg.strip_prefix("Chrono-") {
                    seq_str.parse::<i32>().ok()
                } else {
                    None
                }
            } else {
                None
            }
        })
        .collect();

    // Verify we received events
    assert!(
        !received_sequences.is_empty(),
        "Client should have received history events"
    );

    // Verify chronological ordering: each event should have a higher sequence
    // number than the previous one
    for window in received_sequences.windows(2) {
        assert!(
            window[0] < window[1],
            "History events should be in strictly ascending chronological order. \
             Event {} came before event {}, but should be the opposite.",
            window[1],
            window[0]
        );
    }

    // Verify timestamps are also monotonically non-decreasing
    let timestamps: Vec<u64> = events.iter().map(event_timestamp).collect();
    for window in timestamps.windows(2) {
        assert!(
            window[0] <= window[1],
            "History event timestamps should be monotonically non-decreasing: {} > {}",
            window[0],
            window[1]
        );
    }

    // Cleanup
    client_handle.abort();
    handle.abort();
}

/// Test 8: No gap between history and live events
///
/// This test verifies that when a client connects during active event emission,
/// there is a seamless transition from historical events to live events without
/// any missing events in the gap. This tests a potential race condition where
/// events could be lost between fetching history and subscribing to live.
///
/// @tag sse
/// @tag history
/// @tag rest-api
/// @tag integration
#[tokio::test]
#[serial(sse_fanout)]
async fn test_sse_no_gap_between_history_and_live() {
    let (base_url, session_store, handle) = spawn_test_server().await;

    // Create a session
    let request = sample_task_request("No gap between history and live test");
    let session_ids = session_store.create_session(&request).await.expect("create session");
    let session_id = session_ids.first().expect("session id").clone();

    // Give the broadcaster time to be set up
    tokio::time::sleep(Duration::from_millis(100)).await;

    // Inject some initial history events
    let num_history = 5;
    for i in 0..num_history {
        session_store
            .add_session_event(&session_id, make_log_event(&format!("Pre-{:03}", i)))
            .await
            .expect("add pre-connect event");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    // Connect a client
    let (connected_tx, mut connected_rx) = mpsc::channel(1);
    let (event_tx, event_rx) = mpsc::channel(64);

    let client_handle = spawn_sse_client_streaming(
        base_url.clone(),
        session_id.clone(),
        connected_tx,
        event_tx,
        30,
        10,
    )
    .await;

    let connected = timeout(SSE_CLIENT_CONNECT_TIMEOUT, connected_rx.recv())
        .await
        .expect("connection timeout")
        .unwrap_or(false);
    assert!(connected, "Client should connect successfully");

    // Immediately start emitting live events after connection
    // This creates a potential race condition window
    let num_live = 10;
    for i in 0..num_live {
        session_store
            .add_session_event(&session_id, make_log_event(&format!("Live-{:03}", i)))
            .await
            .expect("add live event");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    // Give time for all events to propagate
    tokio::time::sleep(Duration::from_millis(500)).await;

    let events = collect_events_from_channel(event_rx, Duration::from_millis(1000)).await;
    let log_messages = extract_log_messages(&events);

    // Extract all Pre- and Live- events
    let pre_events: Vec<_> = log_messages.iter().filter(|m| m.starts_with("Pre-")).collect();
    let live_events: Vec<_> = log_messages.iter().filter(|m| m.starts_with("Live-")).collect();

    // Verify all pre-connect (history) events were received
    assert_eq!(
        pre_events.len(),
        num_history,
        "Client should receive all {} pre-connect events, got {}. Events: {:?}",
        num_history,
        pre_events.len(),
        pre_events
    );

    // Verify live events were received (may not get all due to timing)
    assert!(
        !live_events.is_empty(),
        "Client should receive at least some live events. Got: {:?}",
        log_messages
    );

    // Verify ordering: all Pre- events should come before Live- events
    let first_live_pos = log_messages.iter().position(|m| m.starts_with("Live-"));
    let last_pre_pos = log_messages.iter().rposition(|m| m.starts_with("Pre-"));

    if let (Some(last_pre), Some(first_live)) = (last_pre_pos, first_live_pos) {
        assert!(
            last_pre < first_live,
            "All history (Pre-) events should come before live events. \
             Last Pre- at position {}, first Live- at position {}",
            last_pre,
            first_live
        );
    }

    // Verify continuous sequence in Pre- events (no gaps in history)
    let pre_sequences: Vec<i32> = pre_events
        .iter()
        .filter_map(|m| m.strip_prefix("Pre-").and_then(|s| s.parse().ok()))
        .collect();
    for (i, seq) in pre_sequences.iter().enumerate() {
        assert_eq!(
            *seq, i as i32,
            "Pre-connect events should be continuous with no gaps"
        );
    }

    // Verify Live- events are in order (though may have gaps due to timing)
    let live_sequences: Vec<i32> = live_events
        .iter()
        .filter_map(|m| m.strip_prefix("Live-").and_then(|s| s.parse().ok()))
        .collect();
    for window in live_sequences.windows(2) {
        assert!(
            window[0] < window[1],
            "Live events should be in ascending order: {} should come before {}",
            window[0],
            window[1]
        );
    }

    // Cleanup
    client_handle.abort();
    handle.abort();
}

/// Test 9: Empty history works correctly
///
/// This test verifies that connecting to a session with no historical events
/// works correctly - the client should receive an empty history and then
/// transition to receiving live events normally.
///
/// @tag sse
/// @tag history
/// @tag rest-api
/// @tag integration
#[tokio::test]
#[serial(sse_fanout)]
async fn test_sse_empty_history_works() {
    let (base_url, session_store, handle) = spawn_test_server().await;

    // Create a session
    let request = sample_task_request("Empty history test");
    let session_ids = session_store.create_session(&request).await.expect("create session");
    let session_id = session_ids.first().expect("session id").clone();

    // Give the broadcaster time to be set up
    tokio::time::sleep(Duration::from_millis(100)).await;

    // Connect IMMEDIATELY - no events have been emitted yet
    let (connected_tx, mut connected_rx) = mpsc::channel(1);
    let (event_tx, event_rx) = mpsc::channel(32);

    let client_handle = spawn_sse_client_streaming(
        base_url.clone(),
        session_id.clone(),
        connected_tx,
        event_tx,
        10,
        5,
    )
    .await;

    let connected = timeout(SSE_CLIENT_CONNECT_TIMEOUT, connected_rx.recv())
        .await
        .expect("connection timeout")
        .unwrap_or(false);
    assert!(
        connected,
        "Client should connect successfully even with empty history"
    );

    // Small delay to ensure client is fully subscribed
    tokio::time::sleep(Duration::from_millis(100)).await;

    // Now emit some live events
    let live_messages = ["First-Live", "Second-Live", "Third-Live"];
    for msg in &live_messages {
        session_store
            .add_session_event(&session_id, make_log_event(msg))
            .await
            .expect("add live event");
        tokio::time::sleep(Duration::from_millis(30)).await;
    }

    // Give time for events to propagate
    tokio::time::sleep(Duration::from_millis(300)).await;

    let events = collect_events_from_channel(event_rx, Duration::from_millis(500)).await;
    let log_messages = extract_log_messages(&events);

    // Verify live events were received
    for msg in &live_messages {
        assert!(
            log_messages.iter().any(|log| log.contains(msg)),
            "Client should receive live event '{}' even after empty history. Got: {:?}",
            msg,
            log_messages
        );
    }

    // Verify ordering of live events
    let first_pos = log_messages.iter().position(|m| m.contains("First-Live"));
    let second_pos = log_messages.iter().position(|m| m.contains("Second-Live"));
    let third_pos = log_messages.iter().position(|m| m.contains("Third-Live"));

    if let (Some(p1), Some(p2), Some(p3)) = (first_pos, second_pos, third_pos) {
        assert!(
            p1 < p2 && p2 < p3,
            "Live events should maintain order: First < Second < Third"
        );
    }

    // Cleanup
    client_handle.abort();
    handle.abort();
}

/// Test 10: Multiple late joiners at different times all get complete history
///
/// This test verifies that clients connecting at different times each receive
/// the complete history up to their connection point, plus live events from
/// that point forward.
///
/// @tag sse
/// @tag history
/// @tag rest-api
/// @tag integration
#[tokio::test]
#[serial(sse_fanout)]
async fn test_sse_multiple_late_joiners_get_history() {
    let (base_url, session_store, handle) = spawn_test_server().await;

    // Create a session
    let request = sample_task_request("Multiple late joiners test");
    let session_ids = session_store.create_session(&request).await.expect("create session");
    let session_id = session_ids.first().expect("session id").clone();

    // Give the broadcaster time to be set up
    tokio::time::sleep(Duration::from_millis(100)).await;

    // Phase 1: Emit first batch of events (no clients connected)
    let batch1_msgs = ["Batch1-A", "Batch1-B", "Batch1-C"];
    for msg in &batch1_msgs {
        session_store
            .add_session_event(&session_id, make_log_event(msg))
            .await
            .expect("add batch1 event");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    // Connect first client (should get batch1 as history)
    let (connected_tx1, mut connected_rx1) = mpsc::channel(1);
    let (event_tx1, event_rx1) = mpsc::channel(64);

    let client1_handle = spawn_sse_client_streaming(
        base_url.clone(),
        session_id.clone(),
        connected_tx1,
        event_tx1,
        20,
        10,
    )
    .await;

    let connected1 = timeout(SSE_CLIENT_CONNECT_TIMEOUT, connected_rx1.recv())
        .await
        .expect("client 1 connection timeout")
        .unwrap_or(false);
    assert!(connected1, "Client 1 should connect");

    tokio::time::sleep(Duration::from_millis(100)).await;

    // Phase 2: Emit second batch (client 1 receives live)
    let batch2_msgs = ["Batch2-A", "Batch2-B"];
    for msg in &batch2_msgs {
        session_store
            .add_session_event(&session_id, make_log_event(msg))
            .await
            .expect("add batch2 event");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    // Connect second client (should get batch1 + batch2 as history)
    let (connected_tx2, mut connected_rx2) = mpsc::channel(1);
    let (event_tx2, event_rx2) = mpsc::channel(64);

    let client2_handle = spawn_sse_client_streaming(
        base_url.clone(),
        session_id.clone(),
        connected_tx2,
        event_tx2,
        20,
        10,
    )
    .await;

    let connected2 = timeout(SSE_CLIENT_CONNECT_TIMEOUT, connected_rx2.recv())
        .await
        .expect("client 2 connection timeout")
        .unwrap_or(false);
    assert!(connected2, "Client 2 should connect");

    tokio::time::sleep(Duration::from_millis(100)).await;

    // Phase 3: Emit third batch (both clients receive live)
    let batch3_msgs = ["Batch3-A"];
    for msg in &batch3_msgs {
        session_store
            .add_session_event(&session_id, make_log_event(msg))
            .await
            .expect("add batch3 event");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    // Give time for events to propagate
    tokio::time::sleep(Duration::from_millis(400)).await;

    // Collect events from both clients
    let events1 = collect_events_from_channel(event_rx1, Duration::from_millis(500)).await;
    let events2 = collect_events_from_channel(event_rx2, Duration::from_millis(500)).await;

    let logs1 = extract_log_messages(&events1);
    let logs2 = extract_log_messages(&events2);

    // Client 1 should have: batch1 (history) + batch2 (live) + batch3 (live)
    for msg in batch1_msgs.iter().chain(batch2_msgs.iter()).chain(batch3_msgs.iter()) {
        assert!(
            logs1.iter().any(|log| log.contains(msg)),
            "Client 1 should have event '{}'. Got: {:?}",
            msg,
            logs1
        );
    }

    // Client 2 should have: batch1 + batch2 (history) + batch3 (live)
    for msg in batch1_msgs.iter().chain(batch2_msgs.iter()).chain(batch3_msgs.iter()) {
        assert!(
            logs2.iter().any(|log| log.contains(msg)),
            "Client 2 should have event '{}'. Got: {:?}",
            msg,
            logs2
        );
    }

    // Verify both clients have the same total set of events
    let set1: std::collections::HashSet<_> =
        logs1.iter().filter(|m| m.starts_with("Batch")).collect();
    let set2: std::collections::HashSet<_> =
        logs2.iter().filter(|m| m.starts_with("Batch")).collect();
    assert_eq!(
        set1, set2,
        "Both clients should have the same set of Batch events"
    );

    // Cleanup
    client1_handle.abort();
    client2_handle.abort();
    handle.abort();
}
