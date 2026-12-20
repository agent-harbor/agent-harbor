// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use std::{
    collections::HashMap,
    fs::{File, metadata},
    io::Write,
    sync::Arc,
    time::Duration,
};

use ah_config_types::sandbox::{SandboxConfig, SandboxLimits, stable_test_sandbox_config};
use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild};
use ah_local_db::Database;
use ah_rest_api_contract::{
    CreateTaskRequest, OutputConfig, RepoConfig, RepoMode, RuntimeConfig, RuntimeType,
};
use ah_rest_client::{AuthConfig, RestClient};
use ah_rest_server::{
    Server, ServerConfig,
    fleet_assignment::DynamicHostRegistry,
    models::{DatabaseSessionStore, SessionStore},
    sandbox_defaults::{SandboxHostCapacity, SandboxHostCapacityProvider},
    state::{AppState, TaskContextFileRegistry},
};
use tokio::task::JoinHandle;
use uuid::Uuid;

const GIB: u64 = 1024 * 1024 * 1024;

struct TestLog {
    path: std::path::PathBuf,
    file: File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let mut path = std::env::temp_dir();
        path.push(format!("ah-rest-m6-{name}-{}.log", Uuid::new_v4()));
        let file = File::create(&path).expect("create M6 test log");
        Self { path, file }
    }

    fn record(&mut self, message: impl AsRef<str>) {
        writeln!(self.file, "{}", message.as_ref()).expect("write M6 test log");
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let size = metadata(&self.path).map(|m| m.len()).unwrap_or(0);
            let mut stderr = std::io::stderr().lock();
            let _ = writeln!(stderr, "test log: {} ({} bytes)", self.path.display(), size);
        }
    }
}

struct FixedSandboxHostCapacityProvider {
    capacity: SandboxHostCapacity,
}

impl SandboxHostCapacityProvider for FixedSandboxHostCapacityProvider {
    fn host_capacity(&self) -> SandboxHostCapacity {
        self.capacity
    }
}

struct M6Server {
    base_url: String,
    handle: JoinHandle<ah_rest_server::ServerResult<()>>,
}

impl Drop for M6Server {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

async fn spawn_m6_server(host_memory_bytes: u64) -> anyhow::Result<M6Server> {
    let db = Arc::new(Database::open_in_memory().await?);
    let store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    let session_store: Arc<dyn SessionStore> = store;
    let cipher = Arc::new(ah_bot_manager::TokenCipher::generate());
    let data_key_manager = Arc::new(ah_bot_manager::TenantDataKeyManager::new(
        Arc::clone(&db),
        Arc::clone(&cipher),
    ));
    let channel_store: Arc<dyn ah_bot_manager::ChannelStore> = Arc::new(
        ah_bot_manager::DbChannelStore::new(Arc::clone(&db), Arc::clone(&data_key_manager)),
    );
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        enable_cors: true,
        ..ServerConfig::default()
    };

    let m2_state_for_test =
        ah_rest_server::dependencies::build_default_telegram_m2_state(Arc::clone(&db));
    let chat_room_bindings_for_test =
        ah_rest_server::dependencies::build_default_chat_room_binding_store(Arc::clone(&db));

    let state = AppState {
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
        session_store: Arc::clone(&session_store),
        background_session_store: session_store,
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
        sandbox_host_capacity: Arc::new(FixedSandboxHostCapacityProvider {
            capacity: SandboxHostCapacity {
                available_cpus: Some(24),
                physical_memory_bytes: Some(host_memory_bytes),
            },
        }),
        server_port: None,
        ahr_event_writers: None,
        tray_metrics: None,
        fleet_balance: None,
        fleet_remedy_events: Default::default(),
        multi_server_tray: None,
        servers_catalog_observer: None,
        task_context_files: Arc::new(TaskContextFileRegistry::new()),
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

    let server = Server::with_state(config, state).await?;
    let bound = server.bind().await?;
    let base_url = format!("http://{}", bound.local_addr());
    let handle = tokio::spawn(bound.serve());
    wait_for_health(&base_url).await;

    Ok(M6Server { base_url, handle })
}

async fn wait_for_health(base_url: &str) {
    let client = reqwest::Client::new();
    let healthz = format!("{base_url}/api/v1/healthz");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        if let Ok(response) = client.get(&healthz).send().await {
            if response.status().is_success() {
                return;
            }
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "server did not become healthy at {healthz}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

fn sample_task_request(prompt: &str, sandbox: SandboxConfig) -> CreateTaskRequest {
    CreateTaskRequest {
        execution_profile: None,
        budget: None,
        org_id: None,
        project_id: None,
        prompt: prompt.to_string(),
        repo: RepoConfig {
            mode: RepoMode::None,
            url: None,
            branch: None,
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
        sandbox: Some(sandbox),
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
        output: OutputConfig::default(),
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

#[tokio::test]
async fn e2e_complete_rest_m6_explicit_sandbox_overrides_default() -> anyhow::Result<()> {
    let mut log = TestLog::new("explicit-sandbox-overrides-default");
    let server = spawn_m6_server(10 * GIB).await?;
    let client = RestClient::from_url(&server.base_url, AuthConfig::default())?;

    let default_response = client
        .create_task(&sample_task_request(
            "M6 default sandbox memory policy",
            SandboxConfig::default(),
        ))
        .await?;
    log.record(format!(
        "default task {} sessions {:?}",
        default_response.task_id, default_response.session_ids
    ));
    assert_eq!(default_response.session_ids.len(), 1);

    let default_session = client.get_session(&default_response.session_ids[0]).await?;
    let default_sandbox = default_session.sandbox.as_ref().expect("default sandbox metadata");
    assert_eq!(default_sandbox.debug, Some(true));
    assert_eq!(default_sandbox.containers, Some(true));
    assert_eq!(default_sandbox.vm, Some(true));
    assert_eq!(default_sandbox.allow_kvm, Some(true));
    let default_limits = default_sandbox.limits.as_ref().expect("default limits");
    assert_eq!(default_limits.memory_max.as_deref(), Some("8589934592"));
    assert_eq!(default_limits.memory_high, None);
    assert_eq!(default_limits.cpu_max, None, "no default CPU quota");
    assert_eq!(default_limits.pids_max, Some(24 * 256));
    assert_eq!(default_sandbox.tmpfs_size.as_deref(), Some("4294967296"));

    let mut explicit_sandbox = stable_test_sandbox_config();
    explicit_sandbox.debug = Some(false);
    explicit_sandbox.containers = Some(false);
    explicit_sandbox.vm = Some(false);
    explicit_sandbox.allow_kvm = Some(false);
    explicit_sandbox.limits = Some(SandboxLimits {
        pids_max: Some(777),
        memory_max: Some("4G".to_string()),
        memory_high: Some("2G".to_string()),
        cpu_max: Some("40000 100000".to_string()),
        io_max: Some("8:0 rbps=2048 wbps=2048".to_string()),
    });

    let explicit_response = client
        .create_task(&sample_task_request(
            "M6 explicit sandbox overrides",
            explicit_sandbox,
        ))
        .await?;
    log.record(format!(
        "explicit task {} sessions {:?}",
        explicit_response.task_id, explicit_response.session_ids
    ));
    assert_eq!(explicit_response.session_ids.len(), 1);

    let explicit_session = client.get_session(&explicit_response.session_ids[0]).await?;
    let explicit_sandbox = explicit_session.sandbox.as_ref().expect("explicit sandbox metadata");
    assert_eq!(explicit_sandbox.debug, Some(false));
    assert_eq!(explicit_sandbox.containers, Some(false));
    assert_eq!(explicit_sandbox.vm, Some(false));
    assert_eq!(explicit_sandbox.allow_kvm, Some(false));
    let explicit_limits = explicit_sandbox.limits.as_ref().expect("explicit limits");
    assert_eq!(explicit_limits.pids_max, Some(777));
    assert_eq!(explicit_limits.memory_max.as_deref(), Some("4G"));
    assert_eq!(explicit_limits.memory_high.as_deref(), Some("2G"));
    assert_eq!(explicit_limits.cpu_max.as_deref(), Some("40000 100000"));
    assert_eq!(
        explicit_limits.io_max.as_deref(),
        Some("8:0 rbps=2048 wbps=2048")
    );

    Ok(())
}
