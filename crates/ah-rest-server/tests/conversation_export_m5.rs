// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::Duration,
};

use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild};
use ah_rest_api_contract::{
    CreateTaskRequest, OutputConfig, RepoConfig, RepoMode, RuntimeConfig, RuntimeType,
    SessionEvent, SessionLogLevel, SessionStatus, SessionToolStatus,
};
use ah_rest_server::{
    Server, ServerConfig,
    dependencies::ConversationPdfRenderer,
    fleet_assignment::DynamicHostRegistry,
    models::{InMemorySessionStore, SessionStore},
    state::{AppState, TaskContextFileRegistry},
};
use async_trait::async_trait;
use reqwest::StatusCode;
use serde_json::Value;
use tokio::task::JoinHandle;

struct ExportServer {
    base_url: String,
    handle: JoinHandle<ah_rest_server::ServerResult<()>>,
    store: Arc<dyn SessionStore>,
}

impl Drop for ExportServer {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

#[derive(Default)]
struct FakePdfRenderer {
    last_html: Mutex<Option<String>>,
}

#[async_trait]
impl ConversationPdfRenderer for FakePdfRenderer {
    async fn render_pdf(&self, html: &str) -> anyhow::Result<Vec<u8>> {
        *self.last_html.lock().expect("fake renderer lock") = Some(html.to_string());
        Ok(b"%PDF-1.4\n% fake m5 pdf\n".to_vec())
    }
}

async fn spawn_export_server(
    pdf_renderer: Option<Arc<dyn ConversationPdfRenderer>>,
) -> anyhow::Result<ExportServer> {
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        enable_cors: true,
        ..ServerConfig::default()
    };
    let db = Arc::new(ah_local_db::Database::open_in_memory().await?);
    let store: Arc<dyn SessionStore> = Arc::new(InMemorySessionStore::new());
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
    let state = AppState {
        watch_limits: Default::default(),
        context_asks: Default::default(),
        account_switches: Default::default(),
        onboarding: None,
        marketplace_catalog: ah_rest_server::state::MarketplaceCatalogState::new().into(),
        credentials: None,
        chat_history_keys: ah_rest_server::state::unconfigured_chat_history_keys(),
        session_index: Default::default(),
        db: Arc::clone(&db),
        background_db: Arc::clone(&db),
        badge_service_pool: None,
        config: config.clone(),
        session_store: Arc::clone(&store),
        background_session_store: Arc::clone(&store),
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
        task_context_files: Arc::new(TaskContextFileRegistry::new()),
        pdf_renderer,
        browser_hosts: None,
        direct_sessions: Default::default(),
        handoff_hosts: Default::default(),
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

    Ok(ExportServer {
        base_url,
        handle,
        store,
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

fn sample_task_request() -> CreateTaskRequest {
    CreateTaskRequest {
        execution_profile: None,
        budget: None,
        org_id: None,
        project_id: None,
        prompt: "Export M5 transcript".to_string(),
        repo: RepoConfig {
            mode: RepoMode::Git,
            url: None,
            branch: Some("rest-api-enhancements-and-editor-support".to_string()),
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

async fn seed_completed_session(store: &Arc<dyn SessionStore>) -> anyhow::Result<String> {
    let session_id = store.create_session(&sample_task_request()).await?.pop().expect("session id");
    let mut internal = store.get_session(&session_id).await?.expect("session exists");
    internal.session.status = SessionStatus::Completed;
    store.update_session(&session_id, &internal).await?;
    store
        .add_session_event(
            &session_id,
            SessionEvent::user_input(
                "Export the completed conversation".to_string(),
                "text",
                None,
                None,
                1,
            ),
        )
        .await?;
    store
        .add_session_event(
            &session_id,
            SessionEvent::log(
                SessionLogLevel::Info,
                "feedback: Approved by reviewer".to_string(),
                None,
                2,
            ),
        )
        .await?;
    store
        .add_session_event(
            &session_id,
            SessionEvent::tool_use(
                "bash".to_string(),
                r#"{"cmd":"just test-rust-single test_conversation_export_raw_html_http_response"}"#
                    .to_string(),
                "tool-export-m5".to_string(),
                SessionToolStatus::Started,
                3,
            ),
        )
        .await?;
    store
        .add_session_event(
            &session_id,
            SessionEvent::tool_result(
                "bash".to_string(),
                "raw html endpoint verified".to_string(),
                "tool-export-m5".to_string(),
                SessionToolStatus::Completed,
                4,
            ),
        )
        .await?;
    Ok(session_id)
}

fn response_header(response: &reqwest::Response, name: &str) -> Option<String> {
    response
        .headers()
        .get(name)
        .and_then(|value| value.to_str().ok())
        .map(str::to_string)
}

#[tokio::test]
async fn test_conversation_export_raw_html_http_response() -> anyhow::Result<()> {
    let server = spawn_export_server(None).await?;
    let session_id = seed_completed_session(&server.store).await?;
    let client = reqwest::Client::new();

    let html_response = client
        .get(format!(
            "{}/api/v1/sessions/{}/conversation?format=html",
            server.base_url, session_id
        ))
        .send()
        .await?;
    assert_eq!(html_response.status(), StatusCode::OK);

    let html_content_type =
        response_header(&html_response, "content-type").expect("html content-type header");
    assert!(
        html_content_type.starts_with("text/html"),
        "HTML export must be text/html, got {html_content_type:?}"
    );
    assert!(
        html_content_type.to_ascii_lowercase().contains("charset=utf-8"),
        "HTML export should declare UTF-8, got {html_content_type:?}"
    );
    assert_eq!(
        response_header(&html_response, "x-ah-session-id").as_deref(),
        Some(session_id.as_str())
    );
    assert_eq!(
        response_header(&html_response, "x-ah-export-format").as_deref(),
        Some("html")
    );
    let expected_html_disposition = format!("attachment; filename=\"session-{}.html\"", session_id);
    assert_eq!(
        response_header(&html_response, "content-disposition").as_deref(),
        Some(expected_html_disposition.as_str())
    );

    let html_body = html_response.text().await?;
    assert!(
        html_body.trim_start().starts_with("<!doctype html>"),
        "HTML export must be the raw HTML document body"
    );
    assert!(
        serde_json::from_str::<Value>(&html_body).is_err(),
        "HTML export must not be a JSON envelope"
    );
    assert!(html_body.contains("data-export=\"conversation\""));
    assert!(html_body.contains("data-section=\"session-header\""));
    assert!(html_body.contains("data-role=\"user\""));
    assert!(html_body.contains("data-role=\"feedback\""));
    assert!(html_body.contains("data-role=\"tool-use\""));
    assert!(html_body.contains("data-role=\"tool-result\""));
    assert!(html_body.contains("style=\"background:#ffffff;border:1px solid #d1d5db"));
    assert!(html_body.contains("Export M5 transcript"));
    assert!(html_body.contains("Approved by reviewer"));
    assert!(html_body.contains("raw html endpoint verified"));
    assert!(
        !html_body.trim_start().starts_with('{'),
        "HTML export must not start with a JSON object"
    );

    let markdown_response = client
        .get(format!(
            "{}/api/v1/sessions/{}/conversation?format=markdown",
            server.base_url, session_id
        ))
        .send()
        .await?;
    assert_eq!(markdown_response.status(), StatusCode::OK);
    let markdown_content_type =
        response_header(&markdown_response, "content-type").expect("markdown content-type header");
    assert!(
        markdown_content_type.starts_with("application/json"),
        "Markdown export should keep the legacy JSON envelope, got {markdown_content_type:?}"
    );
    let markdown_json: Value = markdown_response.json().await?;
    assert_eq!(markdown_json["format"], "markdown");
    assert_eq!(
        markdown_json["session_id"].as_str(),
        Some(session_id.as_str())
    );
    let markdown_content = markdown_json["content"].as_str().expect("markdown content is a string");
    assert!(markdown_content.starts_with("# Session: Export M5 transcript"));
    assert!(markdown_content.contains("## User"));
    assert!(markdown_content.contains("### Tool Result: bash (completed)"));

    Ok(())
}

#[tokio::test]
async fn test_conversation_export_pdf_capability_gate() -> anyhow::Result<()> {
    let client = reqwest::Client::new();

    let unavailable = spawn_export_server(None).await?;
    let unavailable_session = seed_completed_session(&unavailable.store).await?;
    let caps: Value = client
        .get(format!(
            "{}/api/v1/platform/capabilities",
            unavailable.base_url
        ))
        .send()
        .await?
        .json()
        .await?;
    assert_eq!(caps["pdfExport"], false);

    let unavailable_pdf = client
        .get(format!(
            "{}/api/v1/sessions/{}/conversation?format=pdf",
            unavailable.base_url, unavailable_session
        ))
        .send()
        .await?;
    assert_eq!(unavailable_pdf.status(), StatusCode::NOT_IMPLEMENTED);

    let fake_renderer = Arc::new(FakePdfRenderer::default());
    let available = spawn_export_server(Some(fake_renderer.clone())).await?;
    let available_session = seed_completed_session(&available.store).await?;
    let caps: Value = client
        .get(format!(
            "{}/api/v1/platform/capabilities",
            available.base_url
        ))
        .send()
        .await?
        .json()
        .await?;
    assert_eq!(caps["pdfExport"], true);

    let pdf = client
        .get(format!(
            "{}/api/v1/sessions/{}/conversation?format=pdf",
            available.base_url, available_session
        ))
        .send()
        .await?;
    assert_eq!(pdf.status(), StatusCode::OK);
    assert_eq!(
        pdf.headers().get("content-type").and_then(|v| v.to_str().ok()),
        Some("application/pdf")
    );
    assert_eq!(
        pdf.headers().get("x-ah-session-id").and_then(|v| v.to_str().ok()),
        Some(available_session.as_str())
    );
    assert_eq!(
        pdf.headers().get("x-ah-export-format").and_then(|v| v.to_str().ok()),
        Some("pdf")
    );
    assert_eq!(
        pdf.headers().get("content-disposition").and_then(|v| v.to_str().ok()),
        Some(format!("attachment; filename=\"session-{}.pdf\"", available_session).as_str())
    );
    let body = pdf.bytes().await?;
    assert_eq!(&body[..], b"%PDF-1.4\n% fake m5 pdf\n");
    assert!(
        !body.starts_with(b"{"),
        "PDF export must not be a JSON envelope"
    );
    assert!(
        fake_renderer
            .last_html
            .lock()
            .expect("fake renderer lock")
            .as_ref()
            .expect("renderer saw html")
            .contains("data-export=\"conversation\"")
    );

    Ok(())
}
