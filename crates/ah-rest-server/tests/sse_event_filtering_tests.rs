// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SSE Event Filtering Integration Tests
//!
//! These tests verify SSE event filtering, session isolation, and event
//! validation for the REST SSE `/events` endpoint. The tests ensure:
//!
//! 1. Session isolation - events from one session don't appear in another's stream
//! 2. Event ordering within a session stream
//! 3. All SessionEvent variants can be streamed correctly
//! 4. SessionStatusEvent field validation
//! 5. SessionLogEvent field validation
//! 6. Event timestamp extraction and validation
//!
//! Future features (marked with #[ignore]):
//! - Event type filtering query parameter (e.g., ?type=Status,Log)
//! - Time range filtering (e.g., ?since=timestamp)
//! - Event count limiting (e.g., ?limit=100)
//!
//! @tag ah-rest-server sse

mod common;

use std::collections::HashMap;
use std::net::TcpListener;
use std::sync::Arc;
use std::time::Duration;

use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild};
use ah_rest_api_contract::{
    CreateTaskRequest, DiffTextFragments, RepoConfig, RepoMode, RuntimeConfig, RuntimeType,
    SessionEvent, SessionLogEvent, SessionLogLevel, SessionPlanEntry, SessionStatus,
    SessionStatusEvent, SessionToolStatus,
};
use ah_rest_server::fleet_assignment::DynamicHostRegistry;
use ah_rest_server::models::{InMemorySessionStore, SessionStore};
use ah_rest_server::state::AppState;
use ah_rest_server::{Server, ServerConfig};
use futures::StreamExt;
use reqwest::Client;
use serial_test::serial;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio::time::timeout;

const SSE_CLIENT_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// Allocate an ephemeral port for testing.
fn free_port() -> std::net::SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind to ephemeral port");
    let addr = listener.local_addr().unwrap();
    drop(listener);
    addr
}

/// Spawn a minimal REST server suitable for SSE filtering testing.
///
/// Returns the base URL, session store, and a handle to abort the server when done.
async fn spawn_test_server() -> (String, Arc<dyn SessionStore>, JoinHandle<()>) {
    let rest_addr = free_port();

    let config = ServerConfig {
        bind_addr: rest_addr,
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
    let base_url = format!("http://{}", rest_addr);

    let handle = tokio::spawn(async move {
        server.run().await.expect("server run");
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

/// Get the event type name for debugging/validation.
fn event_type_name(event: &SessionEvent) -> &'static str {
    match event {
        SessionEvent::Status(_) => "Status",
        SessionEvent::Log(_) => "Log",
        SessionEvent::Error(_) => "Error",
        SessionEvent::Thought(_) => "Thought",
        SessionEvent::ToolUse(_) => "ToolUse",
        SessionEvent::ToolResult(_) => "ToolResult",
        SessionEvent::FileEdit(_) => "FileEdit",
        SessionEvent::FileRead(_) => "FileRead",
        SessionEvent::Diff(_) => "Diff",
        SessionEvent::UserInput(_) => "UserInput",
        SessionEvent::Plan(_) => "Plan",
        SessionEvent::TurnComplete(_) => "TurnComplete",
        SessionEvent::Workspace(_) => "Workspace",
        SessionEvent::SubAgent(_) => "SubAgent",
        SessionEvent::Delegation(_) => "Delegation",
        SessionEvent::Orchestration(_) => "Orchestration",
        SessionEvent::LlmRequest(_) => "LlmRequest",
        SessionEvent::ContextFiles(_) => "ContextFiles",
        SessionEvent::FleetFence(_) => "FleetFence",
        SessionEvent::FleetHost(_) => "FleetHost",
        SessionEvent::SessionStarted(_) => "SessionStarted",
        SessionEvent::SessionAwaitingInput(_) => "SessionAwaitingInput",
        SessionEvent::SessionResumed(_) => "SessionResumed",
        SessionEvent::SessionEnded(_) => "SessionEnded",
        SessionEvent::ProxyCredentialRotated(_) => "ProxyCredentialRotated",
        SessionEvent::ProxyRateLimitAbsorbed(_) => "ProxyRateLimitAbsorbed",
        SessionEvent::DispatcherRestarted(_) => "DispatcherRestarted",
        SessionEvent::AntiHaltingResumeConfirmed(_) => "AntiHaltingResumeConfirmed",
        SessionEvent::SessionLeadershipMigrated(_) => "SessionLeadershipMigrated",
        SessionEvent::AgentQuestion(_) => "AgentQuestion",
        SessionEvent::Participant(_) => "Participant",
        SessionEvent::ContextInjection(_) => "ContextInjection",
        SessionEvent::LoginRequired(_) => "LoginRequired",
        SessionEvent::ApprovalRequired(_) => "ApprovalRequired",
        SessionEvent::LinkSpans(_) => "LinkSpans",
        SessionEvent::SessionWaitingForRateLimitReset(_) => "SessionWaitingForRateLimitReset",
        SessionEvent::SessionRateLimitWaitCompleted(_) => "SessionRateLimitWaitCompleted",
        SessionEvent::SessionAccountSwitched(_) => "SessionAccountSwitched",
        SessionEvent::PriorityChanged(_) => "PriorityChanged",
        SessionEvent::LlmTraffic(_) => "LlmTraffic",
        // Spend Circuit-Breakers M3: the soft-threshold warning, named as its variant.
        SessionEvent::SpendWarning(_) => "SpendWarning",
        SessionEvent::BudgetCircuitBreakerTripped(_) => "BudgetCircuitBreakerTripped",
        SessionEvent::BudgetOverrideApproved(_) => "BudgetOverrideApproved",
        SessionEvent::BudgetConstraintExpired(_) => "BudgetConstraintExpired",
        SessionEvent::LlmTrafficCapReached(_) => "LlmTrafficCapReached",
        SessionEvent::ProxySilence(_) => "ProxySilence",
        SessionEvent::InvestigationVerdict(_) => "InvestigationVerdict",
        SessionEvent::SessionActivityObservation(_) => "SessionActivityObservation",
        SessionEvent::SessionAwaitingInputKind(_) => "SessionAwaitingInputKind",
        SessionEvent::ProxyRateLimitAbsorbedReason(_) => "ProxyRateLimitAbsorbedReason",
        SessionEvent::SessionResumedKind(_) => "SessionResumedKind",
        SessionEvent::SessionGitCommitAttributed(_) => "SessionGitCommitAttributed",
        SessionEvent::SessionPullRequestAttributed(_) => "SessionPullRequestAttributed",
        SessionEvent::SessionRepoInventorySample(_) => "SessionRepoInventorySample",
        SessionEvent::SessionDeepResearchCompleted(_) => "SessionDeepResearchCompleted",
        SessionEvent::SessionGitCommitPatchId(_) => "SessionGitCommitPatchId",
        SessionEvent::SessionGitCommitMessageDigest(_) => "SessionGitCommitMessageDigest",
        SessionEvent::SessionPullRequestMergeObserved(_) => "SessionPullRequestMergeObserved",
        SessionEvent::SessionPullRequestBaseBranch(_) => "SessionPullRequestBaseBranch",
        SessionEvent::AgentCacheReport(_) => "AgentCacheReport",
        SessionEvent::LlmUsage(_) => "LlmUsage",
        SessionEvent::AgentSessionReport(_) => "AgentSessionReport",
        SessionEvent::LlmUsageTiming(_) => "LlmUsageTiming",
        // The derived prevented-halts level the hub publishes (PHM-AREQ1).
        SessionEvent::PreventedHalts(_) => "PreventedHalts",
        SessionEvent::RunnerReport(_) => "RunnerReport",
        SessionEvent::ProxyOverloadHold(_) => "ProxyOverloadHold",
        SessionEvent::OverloadResume(_) => "OverloadResume",
        SessionEvent::SessionAccountHandoff(_) => "SessionAccountHandoff",
        SessionEvent::CommandHandedToPerson(_) => "CommandHandedToPerson",
        SessionEvent::CommandReturned(_) => "CommandReturned",
        SessionEvent::SessionSupervision(_) => "SessionSupervision",
        SessionEvent::AntiHalting(_) => "AntiHalting",
    }
}

// =============================================================================
// Test Cases: Session Isolation
// =============================================================================

/// Test 1: Events from one session don't appear in another's stream
///
/// This test verifies that SSE events are properly isolated between sessions.
/// Events emitted in session A should never appear in session B's event stream.
///
/// @tag ah-rest-server sse
#[tokio::test]
#[serial(sse_filtering)]
async fn test_sse_session_isolation() {
    let (base_url, session_store, handle) = spawn_test_server().await;

    // Create two separate sessions
    let request_a = sample_task_request("Session A isolation test");
    let request_b = sample_task_request("Session B isolation test");

    let session_ids_a = session_store.create_session(&request_a).await.expect("create session A");
    let session_ids_b = session_store.create_session(&request_b).await.expect("create session B");

    let session_id_a = session_ids_a.first().expect("session A id").clone();
    let session_id_b = session_ids_b.first().expect("session B id").clone();

    // Give the broadcasters time to be set up
    tokio::time::sleep(Duration::from_millis(100)).await;

    // Connect SSE clients to both sessions
    let (connected_tx_a, mut connected_rx_a) = mpsc::channel(1);
    let (event_tx_a, event_rx_a) = mpsc::channel(32);

    let (connected_tx_b, mut connected_rx_b) = mpsc::channel(1);
    let (event_tx_b, event_rx_b) = mpsc::channel(32);

    let client_a_handle = spawn_sse_client_streaming(
        base_url.clone(),
        session_id_a.clone(),
        connected_tx_a,
        event_tx_a,
        10,
        5,
    )
    .await;

    let client_b_handle = spawn_sse_client_streaming(
        base_url.clone(),
        session_id_b.clone(),
        connected_tx_b,
        event_tx_b,
        10,
        5,
    )
    .await;

    // Wait for both clients to connect
    let connected_a = timeout(SSE_CLIENT_CONNECT_TIMEOUT, connected_rx_a.recv())
        .await
        .expect("client A connection timeout")
        .unwrap_or(false);
    let connected_b = timeout(SSE_CLIENT_CONNECT_TIMEOUT, connected_rx_b.recv())
        .await
        .expect("client B connection timeout")
        .unwrap_or(false);
    assert!(connected_a && connected_b, "Both clients should connect");

    tokio::time::sleep(Duration::from_millis(100)).await;

    // Inject unique events into each session
    let session_a_messages = ["SessionA-Event-1", "SessionA-Event-2", "SessionA-Event-3"];
    let session_b_messages = ["SessionB-Event-1", "SessionB-Event-2", "SessionB-Event-3"];

    for msg in &session_a_messages {
        session_store
            .add_session_event(&session_id_a, make_log_event(msg))
            .await
            .expect("add event to session A");
        tokio::time::sleep(Duration::from_millis(30)).await;
    }

    for msg in &session_b_messages {
        session_store
            .add_session_event(&session_id_b, make_log_event(msg))
            .await
            .expect("add event to session B");
        tokio::time::sleep(Duration::from_millis(30)).await;
    }

    // Give time for events to propagate
    tokio::time::sleep(Duration::from_millis(300)).await;

    // Collect events from both clients
    let events_a = collect_events_from_channel(event_rx_a, Duration::from_millis(500)).await;
    let events_b = collect_events_from_channel(event_rx_b, Duration::from_millis(500)).await;

    let logs_a = extract_log_messages(&events_a);
    let logs_b = extract_log_messages(&events_b);

    // Verify session A client received session A events
    for msg in &session_a_messages {
        assert!(
            logs_a.iter().any(|log| log.contains(msg)),
            "Session A client should receive session A event: {}. Got: {:?}",
            msg,
            logs_a
        );
    }

    // Verify session A client did NOT receive session B events
    for msg in &session_b_messages {
        assert!(
            !logs_a.iter().any(|log| log.contains(msg)),
            "Session A client should NOT receive session B event: {}. Got: {:?}",
            msg,
            logs_a
        );
    }

    // Verify session B client received session B events
    for msg in &session_b_messages {
        assert!(
            logs_b.iter().any(|log| log.contains(msg)),
            "Session B client should receive session B event: {}. Got: {:?}",
            msg,
            logs_b
        );
    }

    // Verify session B client did NOT receive session A events
    for msg in &session_a_messages {
        assert!(
            !logs_b.iter().any(|log| log.contains(msg)),
            "Session B client should NOT receive session A event: {}. Got: {:?}",
            msg,
            logs_b
        );
    }

    // Cleanup
    client_a_handle.abort();
    client_b_handle.abort();
    handle.abort();
}

// =============================================================================
// Test Cases: Event Ordering
// =============================================================================

/// Test 2: Event ordering within a session stream
///
/// This test verifies that events within a single session are delivered in the
/// correct chronological order based on their emission sequence.
///
/// @tag ah-rest-server sse
#[tokio::test]
#[serial(sse_filtering)]
async fn test_sse_event_ordering_within_session() {
    let (base_url, session_store, handle) = spawn_test_server().await;

    // Create a session
    let request = sample_task_request("Event ordering test");
    let session_ids = session_store.create_session(&request).await.expect("create session");
    let session_id = session_ids.first().expect("session id").clone();

    tokio::time::sleep(Duration::from_millis(100)).await;

    // Connect SSE client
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

    tokio::time::sleep(Duration::from_millis(100)).await;

    // Inject events in a specific order with explicit sequence numbers
    let num_events = 15;
    for i in 0..num_events {
        session_store
            .add_session_event(&session_id, make_log_event(&format!("Order-{:03}", i)))
            .await
            .expect("add event");
        // Small delay to ensure distinct timestamps and ordering
        tokio::time::sleep(Duration::from_millis(15)).await;
    }

    // Give time for events to propagate
    tokio::time::sleep(Duration::from_millis(400)).await;

    let events = collect_events_from_channel(event_rx, Duration::from_millis(500)).await;

    // Extract sequence numbers from log events
    let sequences: Vec<i32> = events
        .iter()
        .filter_map(|e| {
            if let SessionEvent::Log(log) = e {
                let msg = String::from_utf8_lossy(&log.message);
                if let Some(seq_str) = msg.strip_prefix("Order-") {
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
    assert!(!sequences.is_empty(), "Client should have received events");

    // Verify ordering: each event should have a higher sequence number than the previous
    for window in sequences.windows(2) {
        assert!(
            window[0] < window[1],
            "Events should be in strictly ascending order. \
             Event {} came before event {}, but should be the opposite.",
            window[1],
            window[0]
        );
    }

    // Cleanup
    client_handle.abort();
    handle.abort();
}

// =============================================================================
// Test Cases: All SessionEvent Variants
// =============================================================================

/// Test 3: All SessionEvent variants can be streamed
///
/// This test verifies that all 12 SessionEvent variants (Status, Log, Error,
/// Thought, ToolUse, ToolResult, FileEdit, FileRead, Diff, UserInput, Plan,
/// TurnComplete) can be successfully serialized, streamed via SSE, and
/// deserialized on the client side.
///
/// @tag ah-rest-server sse
#[tokio::test]
#[serial(sse_filtering)]
async fn test_sse_all_event_variants_streamable() {
    let (base_url, session_store, handle) = spawn_test_server().await;

    // Create a session
    let request = sample_task_request("All event variants test");
    let session_ids = session_store.create_session(&request).await.expect("create session");
    let session_id = session_ids.first().expect("session id").clone();

    tokio::time::sleep(Duration::from_millis(100)).await;

    // Connect SSE client
    let (connected_tx, mut connected_rx) = mpsc::channel(1);
    let (event_tx, event_rx) = mpsc::channel(64);

    let client_handle = spawn_sse_client_streaming(
        base_url.clone(),
        session_id.clone(),
        connected_tx,
        event_tx,
        20,
        10,
    )
    .await;

    let connected = timeout(SSE_CLIENT_CONNECT_TIMEOUT, connected_rx.recv())
        .await
        .expect("connection timeout")
        .unwrap_or(false);
    assert!(connected, "Client should connect successfully");

    tokio::time::sleep(Duration::from_millis(100)).await;

    let timestamp = chrono::Utc::now().timestamp_millis() as u64;

    // Create and inject all event variants
    let all_events = vec![
        // 1. Status event
        SessionEvent::status(SessionStatus::Running, timestamp),
        // 2. Log event
        SessionEvent::log(
            SessionLogLevel::Info,
            "Test log message".to_string(),
            None,
            timestamp,
        ),
        // 3. Error event
        SessionEvent::error("Test error message".to_string(), timestamp),
        // 4. Thought event
        SessionEvent::thought(
            "Test thought content".to_string(),
            Some("Test reasoning".to_string()),
            timestamp,
        ),
        // 5. ToolUse event
        SessionEvent::tool_use(
            "test_tool".to_string(),
            r#"{"arg": "value"}"#.to_string(),
            "exec-001".to_string(),
            SessionToolStatus::Started,
            timestamp,
        ),
        // 6. ToolResult event
        SessionEvent::tool_result(
            "test_tool".to_string(),
            "Tool output".to_string(),
            "exec-001".to_string(),
            SessionToolStatus::Completed,
            timestamp,
        ),
        // 7. FileEdit event
        SessionEvent::file_edit(
            "/path/to/file.rs".to_string(),
            10,
            5,
            Some("Added new function".to_string()),
            timestamp,
        ),
        // 8. FileRead event
        SessionEvent::file_read_with_range(
            "/path/to/file.rs".to_string(),
            Some(1),
            Some(100),
            timestamp,
        ),
        // 9. Diff event
        SessionEvent::diff(
            "/path/to/file.rs".to_string(),
            Some("exec-002".to_string()),
            DiffTextFragments {
                full_text: Some("old content".to_string()),
                head: None,
                tail: None,
            },
            DiffTextFragments {
                full_text: Some("new content".to_string()),
                head: None,
                tail: None,
            },
            false,
            None,
            timestamp,
        ),
        // 10. UserInput event
        SessionEvent::user_input(
            "User typed this".to_string(),
            "text",
            Some("user-123".to_string()),
            Some("Test User".to_string()),
            timestamp,
        ),
        // 11. Plan event
        SessionEvent::plan(
            vec![SessionPlanEntry {
                content: b"Implement feature X".to_vec(),
                priority: b"high".to_vec(),
                status: b"pending".to_vec(),
            }],
            false,
            timestamp,
        ),
        // 12. TurnComplete event
        SessionEvent::turn_complete("end_turn", 1000, 500, timestamp),
    ];

    // Inject all events
    for event in &all_events {
        session_store
            .add_session_event(&session_id, event.clone())
            .await
            .expect("add event");
        tokio::time::sleep(Duration::from_millis(30)).await;
    }

    // Give time for events to propagate
    tokio::time::sleep(Duration::from_millis(500)).await;

    let received_events = collect_events_from_channel(event_rx, Duration::from_millis(1000)).await;

    // Track which event types we received
    let mut received_types: HashMap<&'static str, bool> = HashMap::new();
    for event in &received_events {
        received_types.insert(event_type_name(event), true);
    }

    // Verify all event types were received
    let expected_types = [
        "Status",
        "Log",
        "Error",
        "Thought",
        "ToolUse",
        "ToolResult",
        "FileEdit",
        "FileRead",
        "Diff",
        "UserInput",
        "Plan",
        "TurnComplete",
    ];

    for event_type in expected_types {
        assert!(
            received_types.get(event_type).copied().unwrap_or(false),
            "Event type '{}' should have been received. Received types: {:?}",
            event_type,
            received_types.keys().collect::<Vec<_>>()
        );
    }

    // Cleanup
    client_handle.abort();
    handle.abort();
}

// =============================================================================
// Test Cases: SessionStatusEvent Field Validation
// =============================================================================

/// Test 4: SessionStatusEvent field validation
///
/// This test verifies that SessionStatusEvent fields (status, timestamp) are
/// correctly serialized and deserialized when streamed via SSE.
///
/// @tag ah-rest-server sse
#[tokio::test]
#[serial(sse_filtering)]
async fn test_sse_status_event_field_validation() {
    let (base_url, session_store, handle) = spawn_test_server().await;
    let test_start_ts = chrono::Utc::now().timestamp_millis() as u64;

    // Create a session
    let request = sample_task_request("Status event validation test");
    let session_ids = session_store.create_session(&request).await.expect("create session");
    let session_id = session_ids.first().expect("session id").clone();

    tokio::time::sleep(Duration::from_millis(100)).await;

    // Connect SSE client
    let (connected_tx, mut connected_rx) = mpsc::channel(1);
    let (event_tx, event_rx) = mpsc::channel(32);

    let client_handle = spawn_sse_client_streaming(
        base_url.clone(),
        session_id.clone(),
        connected_tx,
        event_tx,
        15,
        10,
    )
    .await;

    let connected = timeout(SSE_CLIENT_CONNECT_TIMEOUT, connected_rx.recv())
        .await
        .expect("connection timeout")
        .unwrap_or(false);
    assert!(connected, "Client should connect successfully");

    tokio::time::sleep(Duration::from_millis(100)).await;

    // Test all possible SessionStatus values
    let statuses = [
        SessionStatus::Queued,
        SessionStatus::Provisioning,
        SessionStatus::Running,
        SessionStatus::Pausing,
        SessionStatus::Paused,
        SessionStatus::Resuming,
        SessionStatus::Stopping,
        SessionStatus::Stopped,
        SessionStatus::Completed,
        SessionStatus::Failed,
        SessionStatus::Cancelled,
    ];

    let base_timestamp = chrono::Utc::now().timestamp_millis() as u64;

    for (i, status) in statuses.iter().enumerate() {
        let timestamp = base_timestamp + (i as u64 * 100);
        let event = SessionEvent::status(status.clone(), timestamp);
        session_store
            .add_session_event(&session_id, event)
            .await
            .expect("add status event");
        tokio::time::sleep(Duration::from_millis(30)).await;
    }

    tokio::time::sleep(Duration::from_millis(400)).await;

    let received_events = collect_events_from_channel(event_rx, Duration::from_millis(500)).await;

    // Extract status events and verify their fields
    let status_events: Vec<&SessionStatusEvent> = received_events
        .iter()
        .filter_map(|e| {
            if let SessionEvent::Status(status_event) = e {
                Some(status_event)
            } else {
                None
            }
        })
        .collect();

    // Verify we received status events
    assert!(
        !status_events.is_empty(),
        "Should have received status events"
    );

    // The stream includes historical status events, including the session
    // store's auto-created `Queued` event from `create_session`. Validate
    // timestamps against the scenario start rather than the later live-injection
    // base timestamp so historical replay stays part of the contract.
    for status_event in &status_events {
        // Verify timestamp is within a reasonable range (not 0, not too far in the future)
        assert!(
            status_event.timestamp >= test_start_ts - 1000,
            "Timestamp {} should be at or after test start timestamp {}",
            status_event.timestamp,
            test_start_ts
        );
        assert!(
            status_event.timestamp < base_timestamp + 60_000, // Within 1 minute
            "Timestamp {} should be within reasonable range of base timestamp {}",
            status_event.timestamp,
            base_timestamp
        );

        // Verify status is a valid value (this is compile-time enforced by the enum,
        // but we verify the round-trip works)
        let status_str = status_event.status.to_string();
        assert!(
            !status_str.is_empty(),
            "Status should have a valid string representation"
        );
    }

    // Cleanup
    client_handle.abort();
    handle.abort();
}

// =============================================================================
// Test Cases: SessionLogEvent Field Validation
// =============================================================================

/// Test 5: SessionLogEvent field validation (level, message, tool_execution_id)
///
/// This test verifies that SessionLogEvent fields are correctly serialized
/// and deserialized when streamed via SSE, including all log levels and
/// optional tool_execution_id.
///
/// @tag ah-rest-server sse
#[tokio::test]
#[serial(sse_filtering)]
async fn test_sse_log_event_field_validation() {
    let (base_url, session_store, handle) = spawn_test_server().await;

    // Create a session
    let request = sample_task_request("Log event validation test");
    let session_ids = session_store.create_session(&request).await.expect("create session");
    let session_id = session_ids.first().expect("session id").clone();

    tokio::time::sleep(Duration::from_millis(100)).await;

    // Connect SSE client
    let (connected_tx, mut connected_rx) = mpsc::channel(1);
    let (event_tx, event_rx) = mpsc::channel(32);

    let client_handle = spawn_sse_client_streaming(
        base_url.clone(),
        session_id.clone(),
        connected_tx,
        event_tx,
        10,
        10,
    )
    .await;

    let connected = timeout(SSE_CLIENT_CONNECT_TIMEOUT, connected_rx.recv())
        .await
        .expect("connection timeout")
        .unwrap_or(false);
    assert!(connected, "Client should connect successfully");

    tokio::time::sleep(Duration::from_millis(100)).await;

    let timestamp = chrono::Utc::now().timestamp_millis() as u64;

    // Test all log levels
    let log_events = vec![
        SessionEvent::log(
            SessionLogLevel::Debug,
            "Debug message".to_string(),
            None,
            timestamp,
        ),
        SessionEvent::log(
            SessionLogLevel::Info,
            "Info message".to_string(),
            None,
            timestamp + 1,
        ),
        SessionEvent::log(
            SessionLogLevel::Warn,
            "Warn message".to_string(),
            None,
            timestamp + 2,
        ),
        SessionEvent::log(
            SessionLogLevel::Error,
            "Error message".to_string(),
            None,
            timestamp + 3,
        ),
        // Test with tool_execution_id
        SessionEvent::log(
            SessionLogLevel::Info,
            "Log with tool ID".to_string(),
            Some("tool-exec-123".to_string()),
            timestamp + 4,
        ),
    ];

    for event in &log_events {
        session_store
            .add_session_event(&session_id, event.clone())
            .await
            .expect("add log event");
        tokio::time::sleep(Duration::from_millis(30)).await;
    }

    tokio::time::sleep(Duration::from_millis(400)).await;

    let received_events = collect_events_from_channel(event_rx, Duration::from_millis(500)).await;

    // Extract log events
    let log_event_data: Vec<&SessionLogEvent> = received_events
        .iter()
        .filter_map(|e| {
            if let SessionEvent::Log(log) = e {
                Some(log)
            } else {
                None
            }
        })
        .collect();

    // Verify we received log events
    assert!(
        log_event_data.len() >= 4,
        "Should have received at least 4 log events, got {}",
        log_event_data.len()
    );

    // Track which log levels we received
    let mut received_levels: HashMap<String, bool> = HashMap::new();
    for log in &log_event_data {
        let level_str = match log.level {
            SessionLogLevel::Debug => "debug",
            SessionLogLevel::Info => "info",
            SessionLogLevel::Warn => "warn",
            SessionLogLevel::Error => "error",
        };
        received_levels.insert(level_str.to_string(), true);
    }

    // Verify all log levels were received
    for level in ["debug", "info", "warn", "error"] {
        assert!(
            received_levels.get(level).copied().unwrap_or(false),
            "Log level '{}' should have been received",
            level
        );
    }

    // Verify at least one log event has a tool_execution_id
    let logs_with_tool_id: Vec<_> =
        log_event_data.iter().filter(|log| log.tool_execution_id.is_some()).collect();
    assert!(
        !logs_with_tool_id.is_empty(),
        "At least one log event should have a tool_execution_id"
    );

    // Verify the tool_execution_id value
    let log_with_tool_id = logs_with_tool_id.first().unwrap();
    let tool_id = String::from_utf8_lossy(log_with_tool_id.tool_execution_id.as_ref().unwrap());
    assert_eq!(
        tool_id, "tool-exec-123",
        "Tool execution ID should match the expected value"
    );

    // Cleanup
    client_handle.abort();
    handle.abort();
}

// =============================================================================
// Test Cases: Event Timestamp Validation
// =============================================================================

/// Test 6: Event timestamp extraction and validation
///
/// This test verifies that event timestamps can be correctly extracted from
/// all event types and that they are monotonically increasing within a session.
///
/// @tag ah-rest-server sse
#[tokio::test]
#[serial(sse_filtering)]
async fn test_sse_event_timestamp_validation() {
    // Captured before any work so it is a true lower bound for every event's
    // timestamp (including the status event the session store auto-creates at
    // session creation). The per-event lower-bound check below uses this rather
    // than a fixed `base_ts - 1000` fudge: under load the SSE connection
    // handshake can take a couple of seconds, pushing `base_ts` (captured just
    // before event injection) well past the auto-created event's timestamp and
    // spuriously tripping the old `>= base_ts - 1000` bound.
    let test_start_ts = chrono::Utc::now().timestamp_millis() as u64;
    let (base_url, session_store, handle) = spawn_test_server().await;

    // Create a session
    let request = sample_task_request("Timestamp validation test");
    let session_ids = session_store.create_session(&request).await.expect("create session");
    let session_id = session_ids.first().expect("session id").clone();

    tokio::time::sleep(Duration::from_millis(100)).await;

    // Connect SSE client
    let (connected_tx, mut connected_rx) = mpsc::channel(1);
    let (event_tx, event_rx) = mpsc::channel(32);

    let client_handle = spawn_sse_client_streaming(
        base_url.clone(),
        session_id.clone(),
        connected_tx,
        event_tx,
        15,
        10,
    )
    .await;

    let connected = timeout(SSE_CLIENT_CONNECT_TIMEOUT, connected_rx.recv())
        .await
        .expect("connection timeout")
        .unwrap_or(false);
    assert!(connected, "Client should connect successfully");

    tokio::time::sleep(Duration::from_millis(100)).await;

    // Inject events with incrementing timestamps
    let base_ts = chrono::Utc::now().timestamp_millis() as u64;
    let events = vec![
        SessionEvent::status(SessionStatus::Running, base_ts),
        SessionEvent::log(
            SessionLogLevel::Info,
            "First log".to_string(),
            None,
            base_ts + 100,
        ),
        SessionEvent::thought("Thinking...".to_string(), None, base_ts + 200),
        SessionEvent::tool_use(
            "bash".to_string(),
            "{}".to_string(),
            "exec-1".to_string(),
            SessionToolStatus::Started,
            base_ts + 300,
        ),
        SessionEvent::tool_result(
            "bash".to_string(),
            "output".to_string(),
            "exec-1".to_string(),
            SessionToolStatus::Completed,
            base_ts + 400,
        ),
        SessionEvent::file_edit("/file.rs".to_string(), 1, 0, None, base_ts + 500),
        SessionEvent::turn_complete("end_turn", 100, 50, base_ts + 600),
    ];

    for event in &events {
        session_store
            .add_session_event(&session_id, event.clone())
            .await
            .expect("add event");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    tokio::time::sleep(Duration::from_millis(400)).await;

    let received_events = collect_events_from_channel(event_rx, Duration::from_millis(500)).await;

    // Extract timestamps from all events
    let timestamps: Vec<u64> = received_events.iter().map(event_timestamp).collect();

    // Verify we have timestamps
    assert!(
        !timestamps.is_empty(),
        "Should have received events with timestamps"
    );

    // Verify all timestamps are non-zero and reasonable. The lower bound is the
    // moment the test began (a true floor for all events, including the
    // auto-created session-creation status event), made load-tolerant with a
    // small slack so clock granularity can't trip an off-by-one.
    for ts in &timestamps {
        assert!(*ts > 0, "Timestamp should be non-zero");
        assert!(
            *ts >= test_start_ts - 1000,
            "Timestamp {} should be at or after test start {}",
            ts,
            test_start_ts
        );
    }

    // Verify timestamps are monotonically non-decreasing
    for window in timestamps.windows(2) {
        assert!(
            window[0] <= window[1],
            "Timestamps should be monotonically non-decreasing: {} > {}",
            window[0],
            window[1]
        );
    }

    // Verify we can extract timestamps from different event types
    for event in &received_events {
        let ts = event_timestamp(event);
        assert!(
            ts > 0,
            "timestamp() should work for all event types, failed for {:?}",
            event_type_name(event)
        );
    }

    // Cleanup
    client_handle.abort();
    handle.abort();
}

// =============================================================================
// Test Cases: Future Features (NOT YET IMPLEMENTED)
// =============================================================================

/// Test 7: Event type filtering query parameter
///
/// NOT YET IMPLEMENTED
///
/// This test will verify that clients can filter events by type using a query
/// parameter (e.g., ?type=Status,Log). Only matching event types should be
/// streamed to the client.
///
/// Expected behavior:
/// - GET /api/v1/sessions/{id}/events?type=Status,Log only returns Status and Log events
/// - Unknown types in the filter should be ignored
/// - Empty filter should return all events (default behavior)
///
/// @tag ah-rest-server sse
#[tokio::test]
#[ignore = "NOT YET IMPLEMENTED: Event type filtering query parameter"]
#[serial(sse_filtering)]
async fn test_sse_event_type_filtering_query_param() {
    let (_base_url, _session_store, handle) = spawn_test_server().await;

    // TODO: Implement once the feature is added
    // Expected steps:
    // 1. Create a session and connect with ?type=Status,Log filter
    // 2. Inject various event types (Status, Log, Error, Thought, etc.)
    // 3. Verify only Status and Log events are received
    // 4. Test with different combinations of filters
    // 5. Test with empty filter (should receive all)
    // 6. Test with invalid filter (should receive all or return error)

    handle.abort();
}

/// Test 8: Time range filtering
///
/// NOT YET IMPLEMENTED
///
/// This test will verify that clients can filter events by time range using
/// a query parameter (e.g., ?since=timestamp). Only events with timestamps
/// at or after the specified time should be streamed.
///
/// Expected behavior:
/// - GET /api/v1/sessions/{id}/events?since=1234567890 only returns events after that timestamp
/// - Historical events before the cutoff should be skipped
/// - Live events should still be delivered in real-time
///
/// @tag ah-rest-server sse
#[tokio::test]
#[ignore = "NOT YET IMPLEMENTED: Time range filtering"]
#[serial(sse_filtering)]
async fn test_sse_time_range_filtering() {
    let (_base_url, _session_store, handle) = spawn_test_server().await;

    // TODO: Implement once the feature is added
    // Expected steps:
    // 1. Create a session and inject events at various timestamps
    // 2. Connect with ?since=<timestamp_in_middle> filter
    // 3. Verify only events at or after the timestamp are received
    // 4. Inject new live events and verify they are received
    // 5. Test edge cases: since=0, since=future_timestamp

    handle.abort();
}

/// Test 9: Event count limiting
///
/// NOT YET IMPLEMENTED
///
/// This test will verify that clients can limit the number of events received
/// using a query parameter (e.g., ?limit=100). This is useful for pagination
/// or limiting resource consumption.
///
/// Expected behavior:
/// - GET /api/v1/sessions/{id}/events?limit=100 returns at most 100 events
/// - After reaching the limit, the stream should continue with live events (or close)
/// - Limit should apply to historical events primarily
///
/// @tag ah-rest-server sse
#[tokio::test]
#[ignore = "NOT YET IMPLEMENTED: Event count limiting"]
#[serial(sse_filtering)]
async fn test_sse_event_count_limiting() {
    let (_base_url, _session_store, handle) = spawn_test_server().await;

    // TODO: Implement once the feature is added
    // Expected steps:
    // 1. Create a session and inject many events (e.g., 200)
    // 2. Connect with ?limit=50 filter
    // 3. Verify exactly 50 events are received from history
    // 4. Decide if live events should still be delivered or if stream closes
    // 5. Test edge cases: limit=0, limit=1, limit very large

    handle.abort();
}

/// Test 10: Combined filtering (type + time range + limit)
///
/// NOT YET IMPLEMENTED
///
/// This test will verify that multiple filter parameters can be combined.
///
/// Expected behavior:
/// - GET /api/v1/sessions/{id}/events?type=Log&since=<ts>&limit=50
/// - Should return at most 50 Log events that occurred after the timestamp
///
/// @tag ah-rest-server sse
#[tokio::test]
#[ignore = "NOT YET IMPLEMENTED: Combined filtering"]
#[serial(sse_filtering)]
async fn test_sse_combined_filtering() {
    let (_base_url, _session_store, handle) = spawn_test_server().await;

    // TODO: Implement once the feature is added
    // Expected steps:
    // 1. Create a session with diverse events at various timestamps
    // 2. Connect with combined filters
    // 3. Verify the intersection of all filters is correctly applied
    // 4. Test various combinations

    handle.abort();
}

// =============================================================================
// Test Case: the prevented-halts count the hub publishes (PHM-AREQ1)
// =============================================================================

/// The hub computes a session's prevented-halts count itself and publishes it
/// on the session event stream the WebUI and the TUI already consume
/// (`specs/Prevented-Halts-Metric.md` PHM-AREQ1,
/// `ah_rest_server::handlers::sessions::build_session_event_sse`).
///
/// Two things are asserted over a real SSE connection to a real server:
///
/// 1. **History.** A session whose stored events already hold two
///    prevented-halt episodes (one of them recorded twice) is published as
///    `count = 2` when the stream opens — a surface joining a running or a
///    recorded session is told the count, never left at zero.
/// 2. **Live.** A further episode arriving afterwards is published as
///    `count = 3`, and a retried record of that same episode publishes
///    nothing, because the dedup lives in the one computation.
///
/// The publication frames carry no SSE id, so the client's timeline cursor is
/// untouched; that is checked by the `id:`-less frame the parser accepts here
/// and by the ordering tests in this file, which still pass.
///
/// This fails if `build_session_event_sse` stops folding and publishing, if it
/// publishes a constant, or if the dedup is lost on the publication path.
///
/// @tag ah-rest-server sse
#[tokio::test]
#[serial(sse_filtering)]
async fn e2e_sse_publishes_the_sessions_prevented_halts_count() {
    let (base_url, session_store, handle) = spawn_test_server().await;

    let request = sample_task_request("Prevented halts publication test");
    let session_ids = session_store.create_session(&request).await.expect("create session");
    let session_id = session_ids.first().expect("session id").clone();

    // --- The session's stored history: two episodes, one recorded twice. ---
    for event in [
        SessionEvent::anti_halting_resume_confirmed("iv-1", "interactive", 10),
        SessionEvent::anti_halting_resume_confirmed("iv-1", "interactive", 11),
        SessionEvent::proxy_rate_limit_absorbed("req-1", 1, 1_000, 12),
    ] {
        session_store.add_session_event(&session_id, event).await.expect("add event");
    }
    tokio::time::sleep(Duration::from_millis(100)).await;

    let (connected_tx, mut connected_rx) = mpsc::channel(1);
    let (event_tx, event_rx) = mpsc::channel(64);
    let client_handle = spawn_sse_client_streaming(
        base_url.clone(),
        session_id.clone(),
        connected_tx,
        event_tx,
        60,
        10,
    )
    .await;
    let connected = timeout(SSE_CLIENT_CONNECT_TIMEOUT, connected_rx.recv())
        .await
        .expect("connection timeout")
        .unwrap_or(false);
    assert!(connected, "Client should connect successfully");
    tokio::time::sleep(Duration::from_millis(200)).await;

    // --- A live episode, then a retried record of the same episode. ---
    for event in [
        SessionEvent::dispatcher_restarted("camp-1", 1, 13),
        SessionEvent::dispatcher_restarted("camp-1", 1, 14),
    ] {
        session_store.add_session_event(&session_id, event).await.expect("add event");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    tokio::time::sleep(Duration::from_millis(400)).await;

    let events = collect_events_from_channel(event_rx, Duration::from_millis(600)).await;
    let published: Vec<u64> = events
        .iter()
        .filter_map(|event| match event {
            SessionEvent::PreventedHalts(level) => Some(level.count),
            _ => None,
        })
        .collect();

    assert!(
        !published.is_empty(),
        "the hub published no prevented-halts count; it received {:?}",
        events.iter().map(event_type_name).collect::<Vec<_>>()
    );
    // The history's publication comes first: the two stored episodes, with the
    // repeated record of `iv-1` folded into one.
    assert_eq!(
        published.first().copied(),
        Some(2),
        "the first publication is the fold over the stored history: {published:?}"
    );
    // The live episode raised it to three, and its retry published nothing, so
    // the levels are strictly increasing and end at three.
    assert_eq!(
        published.last().copied(),
        Some(3),
        "the live episode is published: {published:?}"
    );
    assert_eq!(
        published,
        published
            .iter()
            .copied()
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .collect::<Vec<_>>(),
        "each publication is a distinct, increasing level — a retried record publishes none: \
         {published:?}"
    );

    client_handle.abort();
    handle.abort();
}
