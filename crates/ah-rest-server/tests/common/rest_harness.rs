// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Shared REST-server test harness: spins up the real `ah-rest-server` bound to
//! an ephemeral loopback port with an in-memory session store and a
//! caller-supplied [`TaskController`]. Used by the terminal-WS tests (and
//! reusable by any test that needs a real bound server without duplicating the
//! large `AppState` literal).

#![allow(dead_code)]

use std::sync::Arc;

use ah_rest_api_contract::{
    CreateTaskRequest, OutputConfig, OutputFlavorConfig, OutputFormatConfig, RepoConfig, RepoMode,
    RuntimeConfig, RuntimeType,
};
use ah_rest_server::dependencies::TaskController;
use ah_rest_server::models::{DatabaseSessionStore, SessionStore};
use ah_rest_server::{
    Server, ServerConfig, config::AcpConfig, fleet_assignment::DynamicHostRegistry, state::AppState,
};
use tokio::task::JoinHandle;

pub struct RestHarness {
    pub rest_url: String,
    pub session_store: Arc<DatabaseSessionStore>,
    server_handle: JoinHandle<()>,
}

impl RestHarness {
    /// Start a real REST server backed by `controller` and the local durable DB.
    pub async fn start(controller: Arc<dyn TaskController>) -> Self {
        let acp_cfg = AcpConfig {
            enabled: false,
            bind_addr: "127.0.0.1:0".parse().expect("valid ACP bind addr"),
            ..AcpConfig::default()
        };
        let config = ServerConfig {
            bind_addr: "127.0.0.1:0".parse().expect("valid REST bind addr"),
            api_key: None,
            enable_cors: true,
            acp: acp_cfg,
            ..ServerConfig::default()
        };

        Self::start_with_config(controller, config).await
    }

    /// Start a real REST server with caller-supplied production configuration.
    ///
    /// The bind address is still expected to use an ephemeral loopback port;
    /// callers use this entrypoint to exercise config-dependent handler paths
    /// while retaining the same local durable session handoff as [`Self::start`].
    /// Start a server whose onboarding endpoints are backed by `backend`.
    ///
    /// Fleet-Connect M6: the onboarding surface is injected rather than built
    /// in, so a test can drive the real handlers against states a real machine
    /// could not be steered into on demand (`denied`, `offline`).
    pub async fn start_with_onboarding(
        controller: Arc<dyn TaskController>,
        backend: Arc<dyn ah_core::onboard::connection::OnboardingBackend>,
    ) -> Self {
        let acp_cfg = AcpConfig {
            enabled: false,
            bind_addr: "127.0.0.1:0".parse().expect("valid ACP bind addr"),
            ..AcpConfig::default()
        };
        let config = ServerConfig {
            bind_addr: "127.0.0.1:0".parse().expect("valid REST bind addr"),
            api_key: None,
            enable_cors: true,
            acp: acp_cfg,
            ..ServerConfig::default()
        };
        Self::start_inner(controller, config, Some(backend)).await
    }

    pub async fn start_with_config(
        controller: Arc<dyn TaskController>,
        config: ServerConfig,
    ) -> Self {
        Self::start_inner(controller, config, None).await
    }

    async fn start_inner(
        controller: Arc<dyn TaskController>,
        config: ServerConfig,
        onboarding: Option<Arc<dyn ah_core::onboard::connection::OnboardingBackend>>,
    ) -> Self {
        let db = Arc::new(ah_local_db::Database::open_in_memory().await.expect("db"));
        let session_store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
        let cipher = Arc::new(ah_bot_manager::TokenCipher::generate());
        let data_key_manager = Arc::new(ah_bot_manager::TenantDataKeyManager::new(
            Arc::clone(&db),
            Arc::clone(&cipher),
        ));
        let channel_store: Arc<dyn ah_bot_manager::ChannelStore> = Arc::new(
            ah_bot_manager::DbChannelStore::new(Arc::clone(&db), Arc::clone(&data_key_manager)),
        );
        let m2 = ah_rest_server::dependencies::build_default_telegram_m2_state(Arc::clone(&db));
        let chat_room_bindings =
            ah_rest_server::dependencies::build_default_chat_room_binding_store(Arc::clone(&db));

        let app_state = AppState {
            onboarding,
            marketplace_catalog: ah_rest_server::state::MarketplaceCatalogState::new().into(),
            db: Arc::clone(&db),
            background_db: Arc::clone(&db),
            config: config.clone(),
            session_store: session_store.clone(),
            background_session_store: session_store.clone(),
            agentharborfs_snapshots: Arc::new(
                ah_rest_server::agentharborfs_snapshots::AgentHarborFsSnapshotService::new(),
            ),
            task_controller: Some(controller),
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
            task_context_files: std::sync::Arc::new(
                ah_rest_server::state::TaskContextFileRegistry::new(),
            ),
            pdf_renderer: None,
            sdk_tokens: Arc::new(ah_rest_server::sdk_auth::SdkTokenIssuer::new_ephemeral()),
            editor_windows: Arc::new(ah_rest_server::state::EditorWindowRegistry::new()),
            voice_always_on: Arc::new(ah_rest_server::state::VoiceAlwaysOnStore::new()),
            voice_calls: Arc::new(ah_rest_server::state::VoiceCallStore::new()),
            manager_thinking_assistants: Arc::new(
                ah_rest_server::state::ManagerThinkingAssistantStore::new(),
            ),
            hosted_platform: Arc::new(ah_rest_server::state::HostedPlatformStore::new()),
            channel_router: Arc::new(ah_core::communication::ChannelRouter::cli_only()),
            background_channel_store: Arc::clone(&channel_store),
            channel_store,
            data_key_manager,
            platform_telegram_client: m2.0.clone(),
            chat_bindings: m2.1.clone(),
            background_chat_bindings: m2.1.clone(),
            chat_room_bindings: chat_room_bindings.clone(),
            background_chat_room_bindings: chat_room_bindings.clone(),
            chat_workspace_access: None,
            chat_workspace_list: None,
            chat_picker_state: ah_rest_server::channel_inbound::PickerState::new(),
            chat_attention_classifier: None,
            chat_rbac_policy: Some(
                ah_rest_server::dependencies::build_default_chat_rbac_policy(Arc::clone(&db)),
            ),
            chat_rbac_store: ah_rest_server::dependencies::build_default_chat_rbac_store(
                Arc::clone(&db),
            ),
            chat_roles_lookup: None,
            start_token_signer: m2.2.clone(),
            start_token_seen: m2.3.clone(),
            webhook_inboxes: std::sync::Arc::new(ah_bot_manager::WebhookInboxRegistry::new()),
            telegram_api_per_row: None,
            channel_change_notifier: std::sync::Arc::new(ah_bot_manager::LocalBroadcast::new()),
            chat_org_installs: std::sync::Arc::new(ah_bot_manager::ChatOrgInstallStore::new(
                Arc::clone(&db),
            )),
            slack_dispatcher: None,
            slack_api_per_row: None,
            chat_project_bindings: std::sync::Arc::new(
                ah_bot_manager::ChatProjectBindingStore::new(Arc::clone(&db)),
            ),
            chat_webhook_deliveries: std::sync::Arc::new(
                ah_bot_manager::ChatWebhookDeliveryStore::new(Arc::clone(&db)),
            ),
            github_dispatcher: None,
            github_api_per_row: None,
            github_api_client: None,
            github_limiter_registry: std::sync::Arc::new(
                ah_bot_manager::GitHubLimiterRegistry::new(
                    ah_bot_manager::DEFAULT_PER_INSTALL_CONCURRENCY,
                ),
            ),
            github_pause_state: std::sync::Arc::new(ah_bot_manager::GitHubPauseState::new()),
            gitlab_dispatcher: None,
            gitlab_api_per_row: None,
            gitlab_api_client: None,
            gitlab_install_states:
                ah_rest_server::handlers::gitlab_oauth::GitLabInstallStateStore::new(),
            gitlab_refresh_locks: std::sync::Arc::new(
                ah_rest_server::gitlab_inbound::GitLabRefreshLocks::new(),
            ),
            gitlab_reauth_queue: std::sync::Arc::new(
                ah_rest_server::gitlab_inbound::GitLabReauthQueue::new(),
            ),
            linear_dispatcher: None,
            linear_api_per_row: None,
            linear_api_client: None,
            linear_install_states:
                ah_rest_server::handlers::linear_oauth::LinearInstallStateStore::new(),
            linear_complexity_tracker: std::sync::Arc::new(
                ah_bot_manager::LinearComplexityTracker::new(),
            ),
            linear_throttle_queue: std::sync::Arc::new(ah_bot_manager::LinearThrottleQueue::new()),
            linear_refresh_locks: std::sync::Arc::new(
                ah_rest_server::linear_inbound::LinearRefreshLocks::new(),
            ),
            email_dispatcher: None,
            email_api_per_row: None,
            email_quarantine: std::sync::Arc::new(
                ah_rest_server::email_inbound::QuarantineStore::new(),
            ),
            email_supervisor: None,
            whatsapp_dispatcher: None,
            whatsapp_api_per_row: None,
            whatsapp_session_tracker: std::sync::Arc::new(
                ah_bot_manager::SessionWindowTracker::new(),
            ),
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
            notification_awaiters: std::sync::Arc::new(
                ah_notification_routing::PendingAwaitRegistry::new(),
            ),
            ampa_manifest_store: ah_ampa_placement::ManifestStore::new(),
            delegated_agent_session_runtime: None,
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
            scheduled_tasks_wakeup_tx: None,
            scheduled_tasks_shutdown_tx: std::sync::Arc::new(std::sync::Mutex::new(None)),
            vm_session_launcher: ah_rest_server::vm_session_launcher::unconfigured_launcher(),
            ask_service: ah_rest_server::ask_service::unconfigured_ask_service(),
            ask_accounting: std::sync::Arc::new(
                ah_rest_server::ask_service::AskAccounting::default(),
            ),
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
            suggestion_notifier: None,
            share_meter: None,
            grantee_sso_gate: None,
        };

        let server = Server::with_state(config, app_state).await.expect("server");
        let bound = server.bind().await.expect("server bind");
        let rest_addr = bound.local_addr();
        let server_handle = tokio::spawn(async move {
            let _ = bound.serve().await;
        });
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;

        Self {
            rest_url: format!("http://{}", rest_addr),
            session_store,
            server_handle,
        }
    }

    /// Create a session and return its id.
    pub async fn create_session(&self) -> String {
        let request = CreateTaskRequest {
            budget: None,
            prompt: "terminal ws harness".to_string(),
            repo: RepoConfig {
                mode: RepoMode::None,
                url: None,
                branch: None,
                commit: None,
            },
            sudo: None,
            agents: vec![ah_domain_types::AgentChoice {
                agent: ah_domain_types::AgentSoftwareBuild {
                    software: ah_domain_types::AgentSoftware::Claude,
                    version: "latest".to_string(),
                },
                model: "sonnet".to_string(),
                count: 1,
                settings: std::collections::HashMap::new(),
                display_name: None,
                acp_stdio_launch_command: None,
                tier: None,
            }],
            runtime: RuntimeConfig {
                runtime_type: RuntimeType::Local,
                devcontainer_path: None,
                resources: None,
            },
            org_id: None,
            project_id: None,
            labels: std::collections::HashMap::new(),
            workspace: None,
            workspace_path: None,
            working_copy_mode: None,
            sandbox: None,
            secret_shielding: None,
            llm_provider: None,
            statistics: None,
            delivery: None,
            output: OutputConfig {
                format: OutputFormatConfig::Text,
                flavor: OutputFlavorConfig::Native,
                non_interactive: false,
            },
            task_executor: None,
            manager: None,
            webhooks: vec![],
            fleet: None,
            from_snapshot: None,
            context_files: None,
            task_context_files: None,
            with_desktop: None,
            allow_desktop_sharing: false,
            parent_session_id: None,
            extras: None,
            requires: Vec::new(),
        };
        self.session_store
            .create_session(&request)
            .await
            .expect("create session")
            .into_iter()
            .next()
            .expect("at least one session")
    }

    /// The `ws://` URL for the terminal WebSocket of `session_id`.
    pub fn terminal_ws_url(&self, session_id: &str, query: &str) -> String {
        let ws_base = self.rest_url.replacen("http://", "ws://", 1);
        if query.is_empty() {
            format!("{ws_base}/api/v1/sessions/{session_id}/terminal")
        } else {
            format!("{ws_base}/api/v1/sessions/{session_id}/terminal?{query}")
        }
    }

    pub fn shutdown(self) {
        self.server_handle.abort();
    }
}
