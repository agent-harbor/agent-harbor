// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use std::{
    collections::{HashMap, HashSet},
    fs::{File, metadata},
    io::Write,
    process::Stdio,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild};
use ah_local_db::{CreateTaskParams, Database, TaskStore, TenantContext};
use ah_rest_api_contract::{
    CreateTaskRequest, OutputConfig, PauseTaskRequest, RepoConfig, RepoMode, ResumeTaskRequest,
    RuntimeConfig, RuntimeType, SessionEvent, SessionLogLevel, SessionStatus, TaskControlResponse,
    TaskControlStatus, TaskSessionsResponse,
};
use ah_rest_client::{AuthConfig, RestClient};
use ah_rest_server::{
    Server, ServerConfig,
    dependencies::TaskController,
    fleet_assignment::DynamicHostRegistry,
    models::{DatabaseSessionStore, SessionStore},
    state::{AppState, TaskContextFileRegistry},
};
use async_trait::async_trait;
use futures::StreamExt;
use tokio::{process::Child, sync::Mutex, task::JoinHandle};
use uuid::Uuid;

struct TestLog {
    path: std::path::PathBuf,
    file: File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let mut path = std::env::temp_dir();
        path.push(format!("ah-rest-m2-{name}-{}.log", Uuid::new_v4()));
        let file = File::create(&path).expect("create log file");
        Self { path, file }
    }

    fn record(&mut self, msg: impl AsRef<str>) {
        writeln!(self.file, "{}", msg.as_ref()).expect("write log line");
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

#[derive(Clone, Debug, PartialEq, Eq)]
enum LifecycleCall {
    Pause(String),
    Resume(String),
    Stop(String),
    Cancel(String),
}

#[derive(Default)]
struct LifecycleHarness {
    calls: Arc<Mutex<Vec<LifecycleCall>>>,
    fail_on: Arc<Mutex<HashMap<String, String>>>,
    paused: Arc<Mutex<HashSet<String>>>,
    pumps: Arc<Mutex<Vec<JoinHandle<()>>>>,
    children: Arc<Mutex<HashMap<String, Child>>>,
    child_pids: Arc<Mutex<HashMap<String, u32>>>,
    cancel_calls: AtomicUsize,
}

impl LifecycleHarness {
    async fn fail_session(&self, session_id: &str, error: &str) {
        self.fail_on.lock().await.insert(session_id.to_string(), error.to_string());
    }

    async fn clear_failures(&self) {
        self.fail_on.lock().await.clear();
    }

    async fn maybe_fail(&self, session_id: &str) -> anyhow::Result<()> {
        if let Some(error) = self.fail_on.lock().await.get(session_id).cloned() {
            anyhow::bail!("{error}");
        }
        Ok(())
    }

    async fn calls(&self) -> Vec<LifecycleCall> {
        self.calls.lock().await.clone()
    }

    async fn start_log_pump(&self, store: Arc<DatabaseSessionStore>, session_id: String) {
        let paused_sessions = Arc::clone(&self.paused);
        let pump_session_id = session_id.clone();
        let handle = tokio::spawn(async move {
            let mut counter = 0usize;
            loop {
                let paused = paused_sessions.lock().await.contains(&pump_session_id);
                if !paused {
                    counter += 1;
                    let _ = store
                        .add_session_event(
                            &pump_session_id,
                            SessionEvent::log(
                                SessionLogLevel::Info,
                                format!("tool output {counter}"),
                                None,
                                chrono::Utc::now().timestamp_millis() as u64,
                            ),
                        )
                        .await;
                }
                tokio::time::sleep(Duration::from_millis(35)).await;
            }
        });
        self.pumps.lock().await.push(handle);
    }

    async fn register_child(&self, session_id: &str, child: Child) -> u32 {
        let pid = child.id().expect("child pid");
        self.child_pids.lock().await.insert(session_id.to_string(), pid);
        self.children.lock().await.insert(session_id.to_string(), child);
        pid
    }

    async fn pids(&self) -> Vec<u32> {
        self.child_pids.lock().await.values().copied().collect()
    }

    async fn abort_pumps(&self) {
        for handle in self.pumps.lock().await.drain(..) {
            handle.abort();
        }
    }
}

#[async_trait]
impl TaskController for LifecycleHarness {
    async fn stop_task(&self, session_id: &str) -> anyhow::Result<()> {
        self.calls.lock().await.push(LifecycleCall::Stop(session_id.to_string()));
        self.maybe_fail(session_id).await
    }

    async fn pause_task(&self, session_id: &str) -> anyhow::Result<()> {
        self.calls.lock().await.push(LifecycleCall::Pause(session_id.to_string()));
        self.maybe_fail(session_id).await?;
        self.paused.lock().await.insert(session_id.to_string());
        Ok(())
    }

    async fn resume_task(&self, session_id: &str) -> anyhow::Result<()> {
        self.calls.lock().await.push(LifecycleCall::Resume(session_id.to_string()));
        self.maybe_fail(session_id).await?;
        self.paused.lock().await.remove(session_id);
        Ok(())
    }

    async fn cancel_task(&self, session_id: &str) -> anyhow::Result<()> {
        self.calls.lock().await.push(LifecycleCall::Cancel(session_id.to_string()));
        self.cancel_calls.fetch_add(1, Ordering::SeqCst);
        self.maybe_fail(session_id).await?;

        let child = self.children.lock().await.remove(session_id);
        if let Some(mut child) = child {
            let _ = child.start_kill();
            let _ = tokio::time::timeout(Duration::from_secs(5), child.wait()).await??;
        }
        Ok(())
    }
}

struct M2Server {
    base_url: String,
    handle: JoinHandle<ah_rest_server::ServerResult<()>>,
    db: Arc<Database>,
    store: Arc<DatabaseSessionStore>,
    harness: Arc<LifecycleHarness>,
}

impl Drop for M2Server {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

async fn spawn_m2_server() -> anyhow::Result<M2Server> {
    spawn_m2_server_with_recordings_dir(None).await
}

/// [`spawn_m2_server_with_recordings_dir_inline`] behind a pointer.
///
/// The server's start-up is deep in an unoptimized build (see
/// `ah_rest_server::server::ServerFuture`), and a `#[tokio::test]` keeps the
/// test body's future, with every future it awaits inline, on the 2 MiB stack
/// of its test thread. Awaited inline, building the `AppState` and the server
/// here overflowed that stack. Boxed, the test body holds only a pointer; the
/// same pattern as `2d0402799` (box server start-up futures so tests fit their
/// stack).
fn spawn_m2_server_with_recordings_dir(
    recordings_dir: Option<std::path::PathBuf>,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = anyhow::Result<M2Server>> + Send>> {
    Box::pin(spawn_m2_server_with_recordings_dir_inline(recordings_dir))
}

async fn spawn_m2_server_with_recordings_dir_inline(
    recordings_dir: Option<std::path::PathBuf>,
) -> anyhow::Result<M2Server> {
    let db = Arc::new(Database::open_in_memory().await?);
    let store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    let harness = Arc::new(LifecycleHarness::default());

    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        enable_cors: true,
        recordings_dir,
        ..ServerConfig::default()
    };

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
    // A server with a recordings directory writes it through a registry,
    // which keeps the recording summaries the session list reads, as the
    // server's own dependencies wire it.
    let ahr_event_writers = config.recordings_dir.as_ref().map(|recordings_dir| {
        Arc::new(ah_rest_server::ahr_events::AhrEventWriterRegistry::new(
            recordings_dir.clone(),
            config.event_storage_policy,
        ))
    });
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
        session_store: store.clone(),
        background_session_store: store.clone(),
        agentharborfs_snapshots: Arc::new(
            ah_rest_server::agentharborfs_snapshots::AgentHarborFsSnapshotService::new(),
        ),
        task_controller: Some(harness.clone()),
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
        ahr_event_writers,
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

    ah_rest_server::recording_summaries::start(&state);
    let server = Server::with_state(config, state).await?;
    let bound = server.bind().await?;
    let addr = bound.local_addr();
    let base_url = format!("http://{addr}");
    let handle = tokio::spawn(bound.serve());
    wait_for_health(&base_url).await;

    Ok(M2Server {
        base_url,
        handle,
        db,
        store,
        harness,
    })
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

fn sample_task_request(session_count: usize) -> CreateTaskRequest {
    CreateTaskRequest {
        execution_profile: None,
        budget: None,
        org_id: None,
        project_id: None,
        prompt: "complete REST M2 lifecycle test".into(),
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
        working_copy_mode: Some("in_place".into()),
        sandbox: None,
        secret_shielding: None,
        sudo: None,
        agents: vec![AgentChoice {
            agent: AgentSoftwareBuild {
                software: AgentSoftware::Claude,
                version: "latest".into(),
            },
            model: "sonnet".into(),
            count: session_count,
            settings: HashMap::new(),
            display_name: Some("sonnet".into()),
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

async fn create_task_with_sessions(
    db: &Arc<Database>,
    store: &Arc<DatabaseSessionStore>,
    statuses: &[SessionStatus],
) -> anyhow::Result<(String, Vec<String>)> {
    let tenant = TenantContext::default();
    let task_id = Uuid::new_v4().to_string();
    TaskStore::new(db.pool(), &tenant)
        .create(&CreateTaskParams {
            id: Some(ah_local_db::TaskId(task_id.clone())),
            prompt: "complete REST M2 lifecycle test".into(),
            workspace_path: None,
            created_by_user_id: None,
        })
        .await?;

    let ids = store.create_session(&sample_task_request(statuses.len())).await?;
    let db_sessions = ah_local_db::SessionStore::new(db.pool(), &tenant);
    for (session_id, status) in ids.iter().zip(statuses.iter()) {
        let mut record = db_sessions.get(session_id).await?.expect("session record should exist");
        record.task_id = Some(task_id.clone());
        record.status = status.to_string();
        if matches!(
            status,
            SessionStatus::Completed
                | SessionStatus::Failed
                | SessionStatus::Cancelled
                | SessionStatus::Stopped
        ) {
            record.ended_at = Some(chrono::Utc::now().to_rfc3339());
        }
        db_sessions.update(&record).await?;

        let mut internal =
            store.get_session(session_id).await?.expect("internal session should exist");
        internal.session.status = status.clone();
        if record.ended_at.is_some() {
            internal.session.ended_at = Some(chrono::Utc::now());
        }
        store.update_session(session_id, &internal).await?;
    }

    Ok((task_id, ids))
}

fn rest_client(server: &M2Server) -> RestClient {
    RestClient::from_url(&server.base_url, AuthConfig::default()).expect("client")
}

async fn log_count(client: &RestClient, session_id: &str) -> usize {
    let history = client.get_session_events_history(session_id, Some(200)).await.expect("history");
    history
        .get("events")
        .and_then(|v| v.as_array())
        .map(|events| {
            events
                .iter()
                .filter(|event| event.get("type").and_then(|v| v.as_str()) == Some("log"))
                .count()
        })
        .unwrap_or(0)
}

async fn wait_for_log_count(client: &RestClient, session_id: &str, min_count: usize) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        if log_count(client, session_id).await >= min_count {
            return;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "session {session_id} did not reach {min_count} log events"
        );
        tokio::time::sleep(Duration::from_millis(40)).await;
    }
}

async fn collect_task_sse_payloads_until(
    base_url: &str,
    task_id: &str,
    mut predicate: impl FnMut(&[serde_json::Value]) -> bool,
) -> anyhow::Result<Vec<serde_json::Value>> {
    let response = reqwest::Client::new()
        .get(format!("{base_url}/api/v1/tasks/{task_id}/events"))
        .header(reqwest::header::ACCEPT, "text/event-stream")
        .send()
        .await?;
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    let content_type = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default();
    assert!(
        content_type.contains("text/event-stream"),
        "task events should be an SSE stream, got content-type {content_type:?}"
    );

    let mut stream = response.bytes_stream();
    let mut buffer = Vec::new();
    let mut payloads = Vec::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);

    while tokio::time::Instant::now() < deadline && !predicate(&payloads) {
        let chunk = match tokio::time::timeout(Duration::from_millis(250), stream.next()).await {
            Ok(Some(Ok(chunk))) => chunk,
            Ok(Some(Err(err))) => return Err(err.into()),
            Ok(None) => break,
            Err(_) => continue,
        };
        buffer.extend_from_slice(&chunk);
        while let Some(pos) = buffer.windows(2).position(|window| window == b"\n\n") {
            let frame: Vec<u8> = buffer.drain(..pos + 2).collect();
            if let Some(payload) = parse_sse_json_payload(&frame) {
                payloads.push(payload);
                if predicate(&payloads) {
                    return Ok(payloads);
                }
            }
        }
    }

    Ok(payloads)
}

fn parse_sse_json_payload(frame: &[u8]) -> Option<serde_json::Value> {
    let text = String::from_utf8_lossy(frame);
    let mut data = String::new();
    for line in text.lines() {
        if let Some(value) = line.strip_prefix("data:") {
            if !data.is_empty() {
                data.push('\n');
            }
            data.push_str(value.trim_start());
        }
    }
    serde_json::from_str(&data).ok()
}

fn response_ids(response: &TaskControlResponse) -> HashSet<String> {
    response.affected_sessions.iter().map(|session| session.id.clone()).collect()
}

#[tokio::test]
async fn get_task_sessions_treats_existing_session_id_as_standalone_route() -> anyhow::Result<()> {
    let mut log = TestLog::new("standalone-session-task-sessions");
    let server = spawn_m2_server().await?;
    let standalone_ids = server.store.create_session(&sample_task_request(1)).await?;
    let standalone_session_id = standalone_ids.first().expect("standalone session id").clone();
    log.record(format!("standalone_session_id={standalone_session_id}"));

    let response = reqwest::Client::new()
        .get(format!(
            "{}/api/v1/tasks/{standalone_session_id}/sessions",
            server.base_url
        ))
        .send()
        .await?;
    let status = response.status();
    let body = response.text().await?;
    log.record(format!("standalone response status={status} body={body}"));
    assert_eq!(
        status,
        reqwest::StatusCode::OK,
        "standalone session routes should resolve without task-not-found 404s; log={}",
        log.path.display()
    );
    let task_sessions: TaskSessionsResponse = serde_json::from_str(&body)?;
    assert_eq!(task_sessions.task_id, standalone_session_id);
    assert!(
        task_sessions.sessions.is_empty(),
        "standalone session fallback should not invent a task DAG; log={}",
        log.path.display()
    );
    assert_eq!(task_sessions.total, 0);

    let missing_id = format!("missing-{}", Uuid::new_v4());
    let missing = reqwest::Client::new()
        .get(format!(
            "{}/api/v1/tasks/{missing_id}/sessions",
            server.base_url
        ))
        .send()
        .await?;
    let missing_status = missing.status();
    let missing_body = missing.text().await?;
    log.record(format!(
        "missing response status={missing_status} body={missing_body}"
    ));
    assert_eq!(
        missing_status,
        reqwest::StatusCode::NOT_FOUND,
        "genuinely missing task/session ids must remain 404; log={}",
        log.path.display()
    );

    Ok(())
}

#[tokio::test]
async fn get_task_sessions_treats_ahr_only_session_id_as_standalone_route() -> anyhow::Result<()> {
    let mut log = TestLog::new("ahr-only-session-task-sessions");
    let temp = tempfile::tempdir()?;
    let recordings_dir = temp.path().join("recordings");
    std::fs::create_dir_all(&recordings_dir)?;
    let session_id = format!("ahr-only-{}", Uuid::new_v4());

    let registry = ah_rest_server::ahr_events::AhrEventWriterRegistry::new(
        recordings_dir.clone(),
        ah_core::EventStoragePolicy::AhrOnly,
    );
    registry.write_event(
        &session_id,
        &SessionEvent::status(SessionStatus::Running, 1_700_000_001_000),
        0,
    )?;
    registry.flush_session(&session_id);
    log.record(format!(
        "wrote AHR-only session {session_id} under {}",
        recordings_dir.display()
    ));

    let server = spawn_m2_server_with_recordings_dir(Some(recordings_dir)).await?;
    // The list reads recording summaries, which the server's start-up
    // backfill builds for recordings written before it started
    // (Session-Activity-States.md § "Recording summaries are kept as
    // recordings are written"): the session is listed once it reaches it.
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(30);
    let (sessions_status, sessions_body) = loop {
        let sessions_response = reqwest::Client::new()
            .get(format!("{}/api/v1/sessions?perPage=50", server.base_url))
            .send()
            .await?;
        let status = sessions_response.status();
        let body = sessions_response.text().await?;
        if !status.is_success()
            || body.contains(&session_id)
            || tokio::time::Instant::now() >= deadline
        {
            break (status, body);
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    };
    log.record(format!(
        "session list status={sessions_status} body={sessions_body}"
    ));
    assert_eq!(
        sessions_status,
        reqwest::StatusCode::OK,
        "session listing should see AHR-only recordings; log={}",
        log.path.display()
    );
    assert!(
        sessions_body.contains(&session_id),
        "test setup must reproduce an AHR-only session visible to /api/v1/sessions; log={}",
        log.path.display()
    );

    let task_sessions_response = reqwest::Client::new()
        .get(format!(
            "{}/api/v1/tasks/{session_id}/sessions",
            server.base_url
        ))
        .send()
        .await?;
    let task_sessions_status = task_sessions_response.status();
    let task_sessions_body = task_sessions_response.text().await?;
    log.record(format!(
        "task sessions status={task_sessions_status} body={task_sessions_body}"
    ));
    assert_eq!(
        task_sessions_status,
        reqwest::StatusCode::OK,
        "task-session route should accept AHR-only standalone session ids; log={}",
        log.path.display()
    );
    let task_sessions: TaskSessionsResponse = serde_json::from_str(&task_sessions_body)?;
    assert_eq!(task_sessions.task_id, session_id);
    assert!(task_sessions.sessions.is_empty());
    assert_eq!(task_sessions.total, 0);

    Ok(())
}

#[tokio::test]
async fn task_events_stream_replays_events_from_all_task_sessions() -> anyhow::Result<()> {
    let mut log = TestLog::new("task-events-stream");
    let server = spawn_m2_server().await?;
    let (task_id, ids) = create_task_with_sessions(
        &server.db,
        &server.store,
        &[SessionStatus::Running, SessionStatus::Running],
    )
    .await?;
    log.record(format!("task_id={task_id} sessions={ids:?}"));

    server
        .store
        .add_session_event(
            &ids[0],
            SessionEvent::log(
                SessionLogLevel::Info,
                "task-event-alpha".to_string(),
                None,
                1_700_000_001_000,
            ),
        )
        .await?;
    server
        .store
        .add_session_event(
            &ids[1],
            SessionEvent::log(
                SessionLogLevel::Info,
                "task-event-beta".to_string(),
                None,
                1_700_000_001_010,
            ),
        )
        .await?;

    let payloads = collect_task_sse_payloads_until(&server.base_url, &task_id, |payloads| {
        payloads.iter().any(|payload| {
            payload.get("message").and_then(|value| value.as_str()) == Some("task-event-alpha")
        }) && payloads.iter().any(|payload| {
            payload.get("message").and_then(|value| value.as_str()) == Some("task-event-beta")
        })
    })
    .await?;
    log.record(format!("payloads={payloads:?}"));

    let alpha = payloads
        .iter()
        .find(|payload| {
            payload.get("message").and_then(|value| value.as_str()) == Some("task-event-alpha")
        })
        .expect("task stream should include first session event");
    assert_eq!(
        alpha.get("task_id").and_then(|value| value.as_str()),
        Some(task_id.as_str())
    );
    assert_eq!(
        alpha.get("session_id").and_then(|value| value.as_str()),
        Some(ids[0].as_str())
    );

    let beta = payloads
        .iter()
        .find(|payload| {
            payload.get("message").and_then(|value| value.as_str()) == Some("task-event-beta")
        })
        .expect("task stream should include second session event");
    assert_eq!(
        beta.get("task_id").and_then(|value| value.as_str()),
        Some(task_id.as_str())
    );
    assert_eq!(
        beta.get("session_id").and_then(|value| value.as_str()),
        Some(ids[1].as_str())
    );

    Ok(())
}

#[tokio::test]
async fn test_task_lifecycle_fanout_mixed_session_states() -> anyhow::Result<()> {
    let mut log = TestLog::new("fanout-mixed");
    let server = spawn_m2_server().await?;
    let (task_id, ids) = create_task_with_sessions(
        &server.db,
        &server.store,
        &[
            SessionStatus::Running,
            SessionStatus::Paused,
            SessionStatus::Completed,
            SessionStatus::Running,
        ],
    )
    .await?;
    server.harness.fail_session(&ids[3], "injected pause failure").await;

    let response = reqwest::Client::new()
        .post(format!("{}/api/v1/tasks/{task_id}/pause", server.base_url))
        .json(&PauseTaskRequest {
            reason: Some("mixed state test".into()),
        })
        .send()
        .await?;
    assert_eq!(response.status(), reqwest::StatusCode::BAD_GATEWAY);
    let body: TaskControlResponse = response.json().await?;
    log.record(format!("partial body: {body:?}"));

    assert_eq!(body.status, TaskControlStatus::Partial);
    assert_eq!(body.affected_sessions.len(), 1);
    assert_eq!(body.affected_sessions[0].id, ids[0]);
    assert_eq!(body.affected_sessions[0].status, SessionStatus::Paused);
    assert_eq!(body.failed_sessions.len(), 1);
    assert_eq!(body.failed_sessions[0].id, ids[3]);
    assert_eq!(body.failed_sessions[0].status, Some(SessionStatus::Pausing));
    assert!(
        body.failed_sessions[0].error.contains("injected pause failure"),
        "partial failure should include controller error"
    );
    assert!(
        body.skipped_sessions
            .iter()
            .any(|s| s.id == ids[1] && s.reason == "session already paused")
    );
    assert!(
        body.skipped_sessions
            .iter()
            .any(|s| s.id == ids[2] && s.reason == "session already in terminal state")
    );

    let calls_after_first_pause = server.harness.calls().await;
    assert_eq!(
        calls_after_first_pause
            .iter()
            .filter(|call| matches!(call, LifecycleCall::Pause(_)))
            .count(),
        2,
        "only actionable running sessions should reach the runtime controller"
    );

    server.harness.clear_failures().await;
    let client = rest_client(&server);
    let repeated = client.pause_task(&task_id, &PauseTaskRequest::default()).await?;
    log.record(format!("repeated body: {repeated:?}"));
    assert_eq!(repeated.status, TaskControlStatus::Unchanged);
    assert!(repeated.affected_sessions.is_empty());
    assert!(repeated.failed_sessions.is_empty());
    assert_eq!(repeated.skipped_sessions.len(), 4);
    assert_eq!(
        server.harness.calls().await,
        calls_after_first_pause,
        "idempotent repeated pause should not call the runtime controller again"
    );

    Ok(())
}

#[tokio::test]
async fn e2e_complete_rest_m2_pause_resume_task() -> anyhow::Result<()> {
    let mut log = TestLog::new("pause-resume");
    let server = spawn_m2_server().await?;
    let (task_id, ids) = create_task_with_sessions(
        &server.db,
        &server.store,
        &[
            SessionStatus::Running,
            SessionStatus::Running,
            SessionStatus::Completed,
        ],
    )
    .await?;
    let client = rest_client(&server);

    server.harness.start_log_pump(Arc::clone(&server.store), ids[0].clone()).await;
    server.harness.start_log_pump(Arc::clone(&server.store), ids[1].clone()).await;

    wait_for_log_count(&client, &ids[0], 2).await;
    wait_for_log_count(&client, &ids[1], 2).await;

    let paused = client
        .pause_task(
            &task_id,
            &PauseTaskRequest {
                reason: Some("black-box pause".into()),
            },
        )
        .await?;
    log.record(format!("pause body: {paused:?}"));
    assert_eq!(paused.status, TaskControlStatus::Paused);
    assert_eq!(
        response_ids(&paused),
        HashSet::from([ids[0].clone(), ids[1].clone()])
    );
    assert_eq!(paused.skipped_sessions.len(), 1);
    assert_eq!(paused.skipped_sessions[0].id, ids[2]);
    assert_eq!(paused.skipped_sessions[0].status, SessionStatus::Completed);

    let counts_after_pause = (
        log_count(&client, &ids[0]).await,
        log_count(&client, &ids[1]).await,
    );
    tokio::time::sleep(Duration::from_millis(180)).await;
    assert_eq!(
        (
            log_count(&client, &ids[0]).await,
            log_count(&client, &ids[1]).await
        ),
        counts_after_pause,
        "log output must not advance while task is paused"
    );

    let resumed = client
        .resume_task(
            &task_id,
            &ResumeTaskRequest {
                message: Some("continue".into()),
            },
        )
        .await?;
    log.record(format!("resume body: {resumed:?}"));
    assert_eq!(resumed.status, TaskControlStatus::Running);
    assert_eq!(
        response_ids(&resumed),
        HashSet::from([ids[0].clone(), ids[1].clone()])
    );

    wait_for_log_count(&client, &ids[0], counts_after_pause.0 + 1).await;
    wait_for_log_count(&client, &ids[1], counts_after_pause.1 + 1).await;

    server.harness.abort_pumps().await;
    Ok(())
}

#[tokio::test]
async fn e2e_complete_rest_m2_stop_stops_actionable_sessions() -> anyhow::Result<()> {
    let mut log = TestLog::new("stop-actionable");
    let server = spawn_m2_server().await?;
    let (task_id, ids) = create_task_with_sessions(
        &server.db,
        &server.store,
        &[
            SessionStatus::Running,
            SessionStatus::Paused,
            SessionStatus::Completed,
            SessionStatus::Running,
        ],
    )
    .await?;
    let client = rest_client(&server);

    let stopped = client.stop_task(&task_id).await?;
    log.record(format!("stop body: {stopped:?}"));

    assert_eq!(stopped.status, TaskControlStatus::Stopped);
    assert_eq!(
        response_ids(&stopped),
        HashSet::from([ids[0].clone(), ids[1].clone(), ids[3].clone()])
    );
    assert_eq!(stopped.skipped_sessions.len(), 1);
    assert_eq!(stopped.skipped_sessions[0].id, ids[2]);
    assert_eq!(stopped.skipped_sessions[0].status, SessionStatus::Completed);

    let calls_after_stop = server.harness.calls().await;
    assert_eq!(
        calls_after_stop
            .iter()
            .filter(|call| matches!(call, LifecycleCall::Stop(_)))
            .count(),
        3,
        "stop should reach the runtime controller for every non-terminal session"
    );

    let repeated = client.stop_task(&task_id).await?;
    log.record(format!("repeated stop body: {repeated:?}"));
    assert_eq!(repeated.status, TaskControlStatus::Unchanged);
    assert!(repeated.affected_sessions.is_empty());
    assert_eq!(
        server.harness.calls().await,
        calls_after_stop,
        "idempotent repeated stop must not call controller again"
    );

    Ok(())
}

#[tokio::test]
async fn e2e_complete_rest_m2_cancel_kills_running_processes() -> anyhow::Result<()> {
    let mut log = TestLog::new("cancel-kills");
    let server = spawn_m2_server().await?;
    let (task_id, ids) = create_task_with_sessions(
        &server.db,
        &server.store,
        &[
            SessionStatus::Running,
            SessionStatus::Running,
            SessionStatus::Completed,
        ],
    )
    .await?;
    let client = rest_client(&server);

    for session_id in ids.iter().take(2) {
        let child = long_running_child()?;
        let pid = server.harness.register_child(session_id, child).await;
        log.record(format!("spawned child {pid} for {session_id}"));
    }
    let pids = server.harness.pids().await;

    let mut stream = client.stream_session_events(&ids[0]).await?;
    let cancelled = client.cancel_task(&task_id).await?;
    log.record(format!("cancel body: {cancelled:?}"));

    assert_eq!(cancelled.status, TaskControlStatus::Cancelled);
    assert_eq!(
        response_ids(&cancelled),
        HashSet::from([ids[0].clone(), ids[1].clone()])
    );
    assert_eq!(cancelled.skipped_sessions.len(), 1);
    assert_eq!(cancelled.skipped_sessions[0].id, ids[2]);

    let saw_cancel_sse = tokio::time::timeout(Duration::from_secs(5), async {
        while let Some(event) = stream.next().await {
            if matches!(event?, SessionEvent::Status(status) if status.status == SessionStatus::Cancelled) {
                return Ok::<bool, ah_rest_client::RestClientError>(true);
            }
        }
        Ok(false)
    })
    .await??;
    assert!(saw_cancel_sse, "SSE stream should report cancellation");

    for pid in pids {
        assert!(!process_exists(pid), "child process {pid} should be gone");
    }

    let history = client.get_session_events_history(&ids[0], Some(200)).await?;
    let saw_cancel_history = history
        .get("events")
        .and_then(|v| v.as_array())
        .map(|events| {
            events.iter().any(|event| {
                event.get("type").and_then(|v| v.as_str()) == Some("status")
                    && event.get("status").and_then(|v| v.as_str()) == Some("cancelled")
            })
        })
        .unwrap_or(false);
    assert!(saw_cancel_history, "history should report cancellation");

    let cancel_calls = server.harness.cancel_calls.load(Ordering::SeqCst);
    let repeated = client.cancel_task(&task_id).await?;
    log.record(format!("repeated cancel body: {repeated:?}"));
    assert_eq!(repeated.status, TaskControlStatus::Unchanged);
    assert!(repeated.affected_sessions.is_empty());
    assert_eq!(
        server.harness.cancel_calls.load(Ordering::SeqCst),
        cancel_calls,
        "idempotent repeated cancel must not call controller again"
    );

    Ok(())
}

#[tokio::test]
async fn e2e_complete_rest_m2_delete_session_routes_to_force_cancel() -> anyhow::Result<()> {
    let mut log = TestLog::new("delete-session-cancel");
    let server = spawn_m2_server().await?;
    let (_task_id, ids) =
        create_task_with_sessions(&server.db, &server.store, &[SessionStatus::Running]).await?;
    let session_id = ids[0].clone();
    let child = long_running_child()?;
    let pid = server.harness.register_child(&session_id, child).await;
    log.record(format!("spawned child {pid} for {session_id}"));

    let response = reqwest::Client::new()
        .delete(format!("{}/api/v1/sessions/{session_id}", server.base_url))
        .send()
        .await?;
    assert_eq!(
        response.status(),
        reqwest::StatusCode::OK,
        "delete session should return success after the runtime cancel path succeeds"
    );

    let calls = server.harness.calls().await;
    assert_eq!(
        calls,
        vec![LifecycleCall::Cancel(session_id.clone())],
        "DELETE /sessions/:id must route through force-cancel, not graceful stop"
    );
    assert!(
        !process_exists(pid),
        "force-cancel routed from DELETE should terminate child process {pid}"
    );
    assert!(
        server.store.get_session(&session_id).await?.is_none(),
        "deleted session should be removed only after runtime cancellation succeeds"
    );

    Ok(())
}

/// A cancellation that fails does not delete the session.
///
/// `DELETE /sessions/{id}` is the call that stops a session's agent and
/// releases its workspace, and a speculative-research loop records a branch as
/// pruned only when it succeeds. It used to treat any non-outage cancel
/// failure as best-effort and delete the session anyway — answering `200` for
/// a session whose agent might still be running or whose workspace was still
/// held, and removing the only row a retry could release it from. A failed
/// cancel now fails the delete and leaves the session in place; once the
/// cancel can succeed, the same `DELETE` removes it.
#[tokio::test]
async fn e2e_complete_rest_m2_delete_session_keeps_a_session_whose_cancel_failed()
-> anyhow::Result<()> {
    let mut log = TestLog::new("delete-session-cancel-failure");
    let server = spawn_m2_server().await?;
    let (_task_id, ids) =
        create_task_with_sessions(&server.db, &server.store, &[SessionStatus::Running]).await?;
    let session_id = ids[0].clone();
    server
        .harness
        .fail_session(&session_id, "injected workspace release failure")
        .await;

    let delete = || {
        reqwest::Client::new()
            .delete(format!("{}/api/v1/sessions/{session_id}", server.base_url))
            .send()
    };
    let refused = delete().await?;
    let status = refused.status();
    let body = refused.text().await?;
    log.record(format!("failed cancel: {status} {body}"));
    assert!(
        status.is_server_error(),
        "a delete whose cancellation failed must not report success: {status} {body}"
    );
    assert!(
        server.store.get_session(&session_id).await?.is_some(),
        "a session whose cancellation failed must not be deleted"
    );

    server.harness.clear_failures().await;
    let retried = delete().await?;
    assert_eq!(retried.status(), reqwest::StatusCode::OK);
    assert!(server.store.get_session(&session_id).await?.is_none());
    assert_eq!(
        server.harness.calls().await,
        vec![
            LifecycleCall::Cancel(session_id.clone()),
            LifecycleCall::Cancel(session_id.clone())
        ]
    );
    Ok(())
}

fn long_running_child() -> anyhow::Result<Child> {
    #[cfg(unix)]
    {
        Ok(tokio::process::Command::new("sleep")
            .arg("60")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()?)
    }
    #[cfg(windows)]
    {
        // Spawn `ping` directly (no `cmd /C` wrapper) so the registered Child
        // IS the long-running process. If we wrapped it in `cmd /C`, the
        // controller's `start_kill()` would TerminateProcess on cmd.exe and
        // leave ping.exe orphaned — exactly the kind of grandchild leak that
        // makes nextest flag this test as LEAK on Windows.
        Ok(tokio::process::Command::new("ping")
            .args(["-n", "60", "127.0.0.1"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()?)
    }
}

fn process_exists(pid: u32) -> bool {
    #[cfg(unix)]
    {
        unsafe { libc::kill(pid as libc::pid_t, 0) == 0 }
    }
    #[cfg(windows)]
    {
        // Open the process with PROCESS_QUERY_LIMITED_INFORMATION (works for
        // both running and recently-exited zombie processes). If we cannot
        // open it the process either does not exist or has been reaped, so
        // for the purposes of this test we treat that as "gone".
        // GetExitCodeProcess returns STILL_ACTIVE (259) while the process is
        // running and the actual exit code afterwards.
        use std::os::windows::raw::HANDLE;
        const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
        const STILL_ACTIVE: u32 = 259;
        unsafe extern "system" {
            fn OpenProcess(access: u32, inherit: i32, pid: u32) -> HANDLE;
            fn GetExitCodeProcess(handle: HANDLE, code: *mut u32) -> i32;
            fn CloseHandle(handle: HANDLE) -> i32;
        }
        unsafe {
            let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if handle.is_null() {
                return false;
            }
            let mut exit_code: u32 = 0;
            let ok = GetExitCodeProcess(handle, &mut exit_code as *mut u32);
            CloseHandle(handle);
            ok != 0 && exit_code == STILL_ACTIVE
        }
    }
}
