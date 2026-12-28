// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Shared REST-server test harness: spins up the real `ah-rest-server` bound to
//! an ephemeral loopback port with an in-memory session store and a
//! caller-supplied [`TaskController`]. Used by the terminal-WS tests (and
//! reusable by any test that needs a real bound server without duplicating the
//! large `AppState` literal).

#![allow(dead_code)]

use std::sync::Arc;

use crate::dependencies::TaskController;
use crate::models::{DatabaseSessionStore, SessionStore};
use crate::{
    Server, ServerConfig, config::AcpConfig, fleet_assignment::DynamicHostRegistry, state::AppState,
};
use ah_rest_api_contract::{
    CreateTaskRequest, OutputConfig, OutputFlavorConfig, OutputFormatConfig, RepoConfig, RepoMode,
    RuntimeConfig, RuntimeType,
};
use tokio::task::JoinHandle;

pub struct RestHarness {
    pub rest_url: String,
    /// The durable database backing the running server. Exposed so tests can
    /// assert persisted attribution (e.g. Remote-Mode M2 checks that a feedback
    /// response stored `responder_user_id`) via the `ah_local_db` stores.
    pub db: Arc<ah_local_db::Database>,
    pub session_store: Arc<DatabaseSessionStore>,
    /// Fleet-Connect M10: the routing table the server consults to decide
    /// whether a session is server-resident or lives on an enrolled executor.
    /// Empty by default, which means every session routes locally — the
    /// behaviour every pre-existing test expects.
    pub executor_router: Arc<crate::executor_routing::StaticExecutorRouter>,
    /// The presence registry, exposed so a test can register an executor and
    /// bind a real `quinn::Connection` to it.
    pub executor_presence: Arc<crate::executor_presence::ExecutorPresenceRegistry>,
    /// The server's UI credential store (SDS5), so a test can sign in as the
    /// Electron GUI or the WebUI would ([`Self::gui_authorization`]).
    pub ui_auth: Arc<crate::data_auth::UiAuth>,
    /// The server's cache-warmth tracker, wired as production wires it (the
    /// session store's events, the database's learned-lifetime samples and
    /// plan states), so a test can install its clock
    /// ([`crate::cache_warmth::CacheWarmthTracker::use_clock`]).
    pub cache_warmth: crate::cache_warmth::CacheWarmthTracker,
    /// The server's inbox tracker, wired to the session store as production
    /// wires it, with the configuration's `[inbox]` settings.
    pub inbox: crate::inbox::InboxTracker,
    /// The server's reconnect window (`specs/Live-Upgrades.md` OD-5), so a test
    /// can hand it to a recording aggregator as the daemon does.
    pub reconnect_window: crate::reconnect_window::ReconnectWindow,
    /// The server's token issuer, so a test can mint a session capability
    /// token for a session it created, as the executor does for a launch.
    pub sdk_tokens: Arc<crate::sdk_auth::SdkTokenIssuer>,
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
        Self::start_inner(controller, config, Some(backend), None, None, None, false).await
    }

    pub async fn start_with_config(
        controller: Arc<dyn TaskController>,
        config: ServerConfig,
    ) -> Self {
        Self::start_inner(controller, config, None, None, None, None, false).await
    }

    /// [`Self::start_with_config`] over a caller-supplied database instead of
    /// a fresh in-memory one, so a test can stop a server and start another
    /// over the same durable state — a server restart that keeps its sessions
    /// (Self-Hosted-Fleet M6: an attach reconnects across it).
    pub async fn start_with_config_and_database(
        controller: Arc<dyn TaskController>,
        config: ServerConfig,
        database: Arc<ah_local_db::Database>,
    ) -> Self {
        Self::start_inner(controller, config, None, None, None, Some(database), false).await
    }

    /// [`Self::start_with_config`] with the grantee resolver production
    /// installs ([`crate::grantee_resolver::DefaultGranteeResolver`]), over
    /// `database` or a fresh in-memory one. The other constructors install a
    /// stub that resolves every caller as an owner, so a test of what a role
    /// may not do proves nothing on them.
    pub async fn start_with_resolved_roles(
        controller: Arc<dyn TaskController>,
        config: ServerConfig,
        database: Option<Arc<ah_local_db::Database>>,
    ) -> Self {
        Self::start_inner(controller, config, None, None, None, database, true).await
    }

    /// Start a server whose local credentials REST API (Credential-Automation
    /// M12) is backed by `credentials`. Used by the credentials API tests to
    /// seed per-executor health and drive Refresh-now against the M0 mock.
    pub async fn start_with_credentials(
        controller: Arc<dyn TaskController>,
        credentials: Arc<dyn crate::credentials_provider::CredentialsProvider>,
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
        Self::start_inner(
            controller,
            config,
            None,
            Some(credentials),
            None,
            None,
            false,
        )
        .await
    }

    /// Start a server whose session-leadership-migration route
    /// (`POST /api/v1/sessions/{id}/switch-os`) is backed by `switch_os`.
    ///
    /// Session-Leadership-Migration: the target-executor provisioning boundary,
    /// the cross-host blob transport and the clean-clone seam are deployment
    /// wiring, so a test installs them the same way production would — the
    /// handoff orchestration, the content-addressed materialization and the
    /// continuation all run for real against it.
    pub async fn start_with_switch_os(
        controller: Arc<dyn TaskController>,
        switch_os: Arc<crate::switch_os_wiring::SwitchOsWiring>,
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
        Self::start_inner(controller, config, None, None, Some(switch_os), None, false).await
    }

    /// Every `start_*` constructor funnels through here.
    ///
    /// The server-construction future (the full [`AppState`] plus
    /// [`Server::with_state`]) is tens of KiB, and an unoptimized build copies
    /// a future several times on the stack of each `async fn` that holds it
    /// inline. A `#[tokio::test]` thread has a 2 MiB stack and polls the test
    /// body on it, so a test that starts several servers (one per restart, as
    /// `oss_named_api_keys` does) overflowed it once `AppState` grew. Boxing
    /// the construction keeps every caller's future, and the frames that hold
    /// it, a pointer wide.
    async fn start_inner(
        controller: Arc<dyn TaskController>,
        config: ServerConfig,
        onboarding: Option<Arc<dyn ah_core::onboard::connection::OnboardingBackend>>,
        credentials: Option<Arc<dyn crate::credentials_provider::CredentialsProvider>>,
        switch_os: Option<Arc<crate::switch_os_wiring::SwitchOsWiring>>,
        database: Option<Arc<ah_local_db::Database>>,
        resolved_roles: bool,
    ) -> Self {
        Box::pin(Self::start_inner_unboxed(
            controller,
            config,
            onboarding,
            credentials,
            switch_os,
            database,
            resolved_roles,
        ))
        .await
    }

    async fn start_inner_unboxed(
        controller: Arc<dyn TaskController>,
        config: ServerConfig,
        onboarding: Option<Arc<dyn ah_core::onboard::connection::OnboardingBackend>>,
        credentials: Option<Arc<dyn crate::credentials_provider::CredentialsProvider>>,
        switch_os: Option<Arc<crate::switch_os_wiring::SwitchOsWiring>>,
        database: Option<Arc<ah_local_db::Database>>,
        resolved_roles: bool,
    ) -> Self {
        let executor_presence = Arc::new(crate::executor_presence::ExecutorPresenceRegistry::new(
            crate::executor_presence::PresenceConfig::tight_for_tests(),
        ));
        let executor_router = Arc::new(crate::executor_routing::StaticExecutorRouter::new());
        let ui_auth: Arc<crate::data_auth::UiAuth> = Arc::default();
        // The capability registry: the step capabilities and the connector
        // capabilities, with the tiers the served connectors give them
        // (Department-SaaS-Connectors.md § "The connector entries of the
        // registry"). A failure stops the server rather than leaving it with
        // the step capabilities alone.
        let capability_registry = crate::handlers::connector_catalog::load_capability_registry()
            .await
            .expect("the capability registry");

        let db = match database {
            Some(database) => database,
            None => Arc::new(ah_local_db::Database::open_in_memory().await.expect("db")),
        };
        // As the server's own dependencies do: a single-user server keeps a
        // durable record of the sessions it deleted.
        let session_store = DatabaseSessionStore::new(Arc::clone(&db));
        let session_store = Arc::new(if crate::wait_state::kept_on(&config) {
            let recorded = ah_local_db::recorded_session_deletions(db.pool())
                .await
                .expect("the record of deleted sessions");
            session_store.with_recorded_deletions(recorded)
        } else {
            session_store
        });
        let cipher = Arc::new(ah_bot_manager::TokenCipher::generate());
        let data_key_manager = Arc::new(ah_bot_manager::TenantDataKeyManager::new(
            Arc::clone(&db),
            Arc::clone(&cipher),
        ));
        let channel_store: Arc<dyn ah_bot_manager::ChannelStore> = Arc::new(
            ah_bot_manager::DbChannelStore::new(Arc::clone(&db), Arc::clone(&data_key_manager)),
        );
        let m2 = crate::dependencies::build_default_telegram_m2_state(Arc::clone(&db));
        let chat_room_bindings =
            crate::dependencies::build_default_chat_room_binding_store(Arc::clone(&db));

        let cache_warmth = crate::cache_warmth::CacheWarmthTracker::builder()
            .gap_samples(Arc::new(crate::cache_warmth::DatabaseGapSamples::new(
                Arc::clone(&db),
            )))
            .plan_states(
                Arc::new(crate::cache_warmth::DatabasePlanStates::new(Arc::clone(
                    &db,
                ))),
                Some(Arc::clone(db.account_limit_changes())),
            )
            .reach_margin(config.inbox.selector.reach_margin)
            .build();
        let observed_store: Arc<dyn crate::models::SessionStore> = session_store.clone();
        cache_warmth.watch_store(&observed_store);
        // As production wires it (HHP-M4 F7): warmth updates reach each
        // session's topic, which the event stream follows.
        if let Some(topics) = observed_store.active_sessions() {
            drop(topics.spawn_warmth_router(cache_warmth.subscribe()));
        }
        let inbox = crate::inbox::InboxTracker::new(config.inbox.clone());
        let reconnect_window = crate::reconnect_window::ReconnectWindow::default();
        // As `dependencies.rs` wires it: a single-user server whose store
        // keeps the persisted wait state reads it (milestone M16).
        if crate::wait_state::kept_on(&config) && observed_store.wait_state_stream().is_some() {
            inbox.read_rows();
        }
        let sdk_tokens = Arc::new(crate::sdk_auth::SdkTokenIssuer::new_ephemeral());
        inbox.watch_store(&observed_store);
        let app_state = AppState {
            onboarding,
            marketplace_catalog: crate::state::MarketplaceCatalogState::new().into(),
            canvas_replay: Arc::new(crate::handlers::canvas_replay::CanvasReplayStore::new()),
            credentials,
            db: Arc::clone(&db),
            background_db: Arc::clone(&db),
            badge_service_pool: None,
            config: config.clone(),
            chat_history_keys: crate::state::unconfigured_chat_history_keys(),
            session_index: Default::default(),
            session_store: session_store.clone(),
            background_session_store: session_store.clone(),
            agentharborfs_snapshots: Arc::new(
                crate::agentharborfs_snapshots::AgentHarborFsSnapshotService::new(),
            ),
            task_controller: Some(controller),
            agent_catalog: Arc::new(ah_core::agent_catalog::RemoteAgentCatalog::default_catalog()),
            mock_control_state: None,
            starting_point_provider: None,
            starting_point_ownership: Arc::new(crate::state::StartingPointOwnershipRegistry::new()),
            branch_maintenance_service: None,
            branch_maintenance_tracked_refs: Arc::new(Vec::new()),
            branch_maintenance_shutdown_tx: Arc::new(std::sync::Mutex::new(None)),
            host_registry: Arc::new(DynamicHostRegistry::with_standard_hosts()),
            enrollment_service: None,
            sandbox_host_capacity: Arc::new(
                crate::sandbox_defaults::SystemSandboxHostCapacityProvider,
            ),
            server_port: None,
            ahr_event_writers: None,
            tray_metrics: None,
            fleet_balance: None,
            fleet_remedy_events: Default::default(),
            multi_server_tray: None,
            servers_catalog_observer: None,
            task_context_files: std::sync::Arc::new(crate::state::TaskContextFileRegistry::new()),
            pdf_renderer: None,
            browser_hosts: None,
            direct_sessions: Default::default(),
            handoff_hosts: Default::default(),
            sdk_tokens: Arc::clone(&sdk_tokens),
            session_listener: Default::default(),
            session_exporters: Arc::default(),
            ui_auth: Arc::clone(&ui_auth),
            data_access: Default::default(),
            person_credentials: Default::default(),
            approval_front_end_challenges: Default::default(),
            approval_surface_hosts: Default::default(),
            editor_windows: Arc::new(crate::state::EditorWindowRegistry::new()),
            workspace_events: Default::default(),
            side_effects: Default::default(),
            cache_warmth: cache_warmth.clone(),
            proxy_usage: Default::default(),
            plan_worth: Default::default(),
            watch_limits: Default::default(),
            context_asks: Arc::new(crate::context_asks::ContextAskBroker::with_poller_fresh(
                config.context_poller_fresh,
            )),
            account_switches: Default::default(),
            inbox: inbox.clone(),
            reconnect_window: reconnect_window.clone(),
            checkpoint_liveness: Default::default(),
            upgrade_marks: Default::default(),
            voice_always_on: Arc::new(crate::state::VoiceAlwaysOnStore::new()),
            voice_calls: Arc::new(crate::state::VoiceCallStore::new()),
            voice_rings: crate::voice_engine::VoiceCalls::new(&config.voice_call),
            voice_endpoints: std::sync::Arc::new(crate::voice_endpoints::VoiceEndpoints::default()),
            manager_thinking_assistants: Arc::new(
                crate::state::ManagerThinkingAssistantStore::new(),
            ),
            hosted_platform: Arc::new(crate::state::HostedPlatformStore::new()),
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
            chat_picker_state: crate::channel_inbound::PickerState::new(),
            chat_attention_classifier: None,
            chat_rbac_policy: Some(crate::dependencies::build_default_chat_rbac_policy(
                Arc::clone(&db),
            )),
            chat_rbac_store: crate::dependencies::build_default_chat_rbac_store(Arc::clone(&db)),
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
            gitlab_install_states: crate::handlers::gitlab_oauth::GitLabInstallStateStore::new(),
            gitlab_refresh_locks: std::sync::Arc::new(
                crate::gitlab_inbound::GitLabRefreshLocks::new(),
            ),
            gitlab_reauth_queue: std::sync::Arc::new(
                crate::gitlab_inbound::GitLabReauthQueue::new(),
            ),
            linear_dispatcher: None,
            linear_api_per_row: None,
            linear_api_client: None,
            linear_install_states: crate::handlers::linear_oauth::LinearInstallStateStore::new(),
            github_install_states: crate::handlers::github_oauth::GithubInstallStateStore::new(),
            slack_install_states: crate::handlers::slack_oauth::SlackInstallStateStore::new(),
            linear_complexity_tracker: std::sync::Arc::new(
                ah_bot_manager::LinearComplexityTracker::new(),
            ),
            linear_throttle_queue: std::sync::Arc::new(ah_bot_manager::LinearThrottleQueue::new()),
            linear_refresh_locks: std::sync::Arc::new(
                crate::linear_inbound::LinearRefreshLocks::new(),
            ),
            email_dispatcher: None,
            email_api_per_row: None,
            email_quarantine: std::sync::Arc::new(crate::email_inbound::QuarantineStore::new()),
            inbound_email: std::sync::Arc::new(
                crate::inbound_email::InboundEmailApi::unconfigured(),
            ),
            inbound_login_mailboxes: std::sync::Arc::new(
                ah_credentials::login_mailboxes::LoginMailboxes::with_process_key(
                    std::sync::Arc::clone(&db),
                ),
            ),
            email_supervisor: None,
            whatsapp_dispatcher: None,
            whatsapp_api_per_row: None,
            whatsapp_session_tracker: std::sync::Arc::new(
                ah_bot_manager::SessionWindowTracker::new(),
            ),
            whatsapp_rate_limit: std::sync::Arc::new(ah_bot_manager::WhatsAppRateLimitState::new()),
            whatsapp_metrics: std::sync::Arc::new(
                crate::whatsapp_inbound::WhatsAppMetricsRegistry::new(),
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
            executor_presence: Arc::clone(&executor_presence),
            executor_session_router: Some(Arc::clone(&executor_router) as _),
            executor_activator: crate::service_activator::null_activator(),
            executor_activation_wait: std::time::Duration::from_millis(500),
            delegated_agent_outbound_transport: None,
            delegated_agent_outbound_audit_writer: None,
            cost_budget_notifier: None,
            scheduled_tasks_wakeup_tx: None,
            practice_resources: Default::default(),
            scheduled_tasks_clock: std::sync::Arc::new(
                ah_scheduled_tasks_runtime::SystemClock::new(),
            ),
            scheduled_tasks_shutdown_tx: std::sync::Arc::new(std::sync::Mutex::new(None)),
            vm_session_launcher: crate::vm_session_launcher::unconfigured_launcher(),
            sandbox_jobs: Default::default(),
            cloud_capture: Default::default(),
            ask_service: crate::ask_service::unconfigured_ask_service(),
            ask_accounting: std::sync::Arc::new(crate::ask_service::AskAccounting::default()),
            graph_admission: std::sync::Arc::new(crate::task_graph::AlwaysFunded),
            placements: std::sync::Arc::new(crate::placement::PlacementRegistry::new()),
            active_vm_session_launches: std::sync::Arc::new(tokio::sync::Mutex::new(
                std::collections::HashMap::new(),
            )),
            admission: None,
            safety_controller: None,
            sudo_approvals: crate::sudo_approvals::SudoApprovalBridge::new(),
            domain_approvals: crate::domain_approvals::DomainApprovalBridge::new(),
            grantee_resolver: if resolved_roles {
                std::sync::Arc::new(crate::grantee_resolver::DefaultGranteeResolver::new(
                    Arc::clone(&db),
                ))
            } else {
                std::sync::Arc::new(crate::grantee_resolver::StubGranteeResolver::owner())
            },
            capability_registry: std::sync::Arc::new(capability_registry),
            suggestion_notifier: None,
            share_meter: None,
            grantee_sso_gate: None,
            switch_os,
            daemon_channels: Default::default(),
            session_presence: Default::default(),
        };
        crate::recording_summaries::start(&app_state);
        // The lifecycle records name each session's executor at publish
        // (L9), as the server's start wires it.
        Box::pin(crate::session_lifecycle_persist::index_executors(
            &app_state,
        ))
        .await;
        // The roster of active sessions (HHP-M3), seeded before the first
        // request as the server's start seeds it, here awaited so a test's
        // first list already reads it.
        Box::pin(crate::roster::seed(&app_state)).await;

        let server = Server::with_state(config, app_state).await.expect("server");
        let bound = server.bind().await.expect("server bind");
        let rest_addr = bound.local_addr();
        let server_handle = tokio::spawn(async move {
            let _ = bound.serve().await;
        });
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;

        Self {
            rest_url: format!("http://{}", rest_addr),
            db,
            session_store,
            executor_router,
            executor_presence,
            ui_auth,
            cache_warmth,
            inbox,
            reconnect_window,
            sdk_tokens,
            server_handle,
        }
    }

    /// An `Authorization` value with a fresh Electron GUI token, a data
    /// credential for the SDS5 data endpoints (`crate::data_auth`).
    pub fn gui_authorization(&self) -> String {
        let token = self
            .ui_auth
            .mint(crate::data_auth::UiCredentialKind::GuiToken)
            .expect("mint a GUI token");
        format!("{} {token}", crate::data_auth::UI_TOKEN_SCHEME)
    }

    /// Create a session and return its id.
    pub async fn create_session(&self) -> String {
        self.session_store
            .create_session(&Self::sample_task_request())
            .await
            .expect("create session")
            .into_iter()
            .next()
            .expect("at least one session")
    }

    /// A minimal local task request, for a test that needs a live session
    /// (one a session capability token can name) without running an agent.
    pub fn sample_task_request() -> CreateTaskRequest {
        CreateTaskRequest {
            execution_profile: None,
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
            extensions: None,
            requires: Vec::new(),
            origin: None,
            sub_session_launch: None,
            priority: None,
            origin_front_end: None,
            allowed_tools: None,
            completion_criteria: None,
        }
    }

    /// Move a session to `status`, so a test can exercise the paths that only
    /// a finished session reaches.
    ///
    /// Reached through the store rather than by driving the session to
    /// completion, because the property under test is how the HANDLER answers
    /// a terminal status — not how a session gets there.
    pub async fn set_session_status(
        &self,
        session_id: &str,
        status: ah_rest_api_contract::SessionStatus,
    ) {
        let mut session = self
            .session_store
            .get_session(session_id)
            .await
            .expect("read the session")
            .expect("the session exists");
        session.session.status = status;
        self.session_store
            .update_session(session_id, &session)
            .await
            .expect("write the session");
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
