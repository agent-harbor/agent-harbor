// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use crate::mock_control::MockControlState;
use crate::mock_control_store::MockControlSessionStore;
use crate::{
    AcpAgentSpawnConfig, AcpBridge, auto_snapshot,
    config::{DeploymentMode, ServerConfig},
    dependencies::TaskController,
    models::{InternalSession, SessionStore},
    session_status_mirror::DurableSessionStatusMirror,
    state::AppState,
};
use ah_domain_types::WorkspacePrepareOutput;
use ah_local_db::Database;
use ah_rest_api_contract::*;
use ah_scenario_format::{
    AgentEditsData, FileEditSpec, PlaybackEventKind, PlaybackIterator, PlaybackOptions, Scenario,
    ScenarioLoader, ScenarioMatcher, ScenarioRecord, ScenarioSource, SymbolTable,
};
use anyhow::Result;
use async_trait::async_trait;
use chrono::Utc;
use dashmap::DashMap;
use serde_yaml;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use tokio::{
    sync::broadcast,
    time::{Duration, sleep},
};

/// Configuration for workspace provisioning.
///
/// When provided, the server will provision an isolated workspace before
/// spawning the agent, matching the behavior of `ah agent start --working-copy`.
#[derive(Debug, Clone)]
pub struct WorkspaceProvisionConfig {
    /// The working copy mode (e.g., "in_place", "git_worktree", "overlay", "snapshot")
    pub working_copy_mode: String,
    /// The source workspace path (repository root)
    pub source_path: PathBuf,
}

/// Result of workspace provisioning.
#[derive(Debug)]
struct ProvisionedWorkspace {
    /// Path where the agent should execute (may be different from source)
    exec_path: PathBuf,
    /// The actual working copy mode used (may differ from requested if auto)
    #[allow(dead_code)]
    working_copy: String,
    /// The snapshot provider used
    #[allow(dead_code)]
    provider: String,
}

/// Provision an isolated workspace by calling `ah agent workspace prepare`.
///
/// This mirrors the workspace provisioning logic in `ah agent start` - it runs
/// the workspace prepare command and returns the path where the agent should execute.
///
/// # Arguments
/// * `source_path` - The source repository path
/// * `working_copy_mode` - The desired isolation mode ("git_worktree", "overlay", etc.)
///
/// # Returns
/// * `Ok(Some(workspace))` - Successfully provisioned workspace
/// * `Ok(None)` - In-place mode or already in isolated workspace
/// * `Err(_)` - Provisioning failed
async fn provision_workspace(
    source_path: &std::path::Path,
    working_copy_mode: &str,
) -> Result<Option<ProvisionedWorkspace>> {
    // In-place mode doesn't need provisioning - use source directory directly.
    // All other modes (git_worktree, overlay, snapshot, cow-overlay) are provisioned
    // by calling `ah agent workspace prepare`, which returns a separate exec_path.
    if working_copy_mode == "in_place" || working_copy_mode == "in-place" {
        tracing::debug!(
            "Using {} mode, no executor-level workspace provisioning needed",
            working_copy_mode
        );
        return Ok(None);
    }

    // Use the same compatibility mapping as the production executor. In
    // particular, REST's legacy snapshot value means CLI isolated.
    let cli_mode = crate::executor::cli_working_copy_mode(working_copy_mode);

    // Select the appropriate filesystem snapshot provider for the working copy mode.
    // Without an explicit provider, auto-detection picks the highest-scoring provider
    // (e.g., ZFS=90) which may not support the requested mode (ZFS rejects worktree mode)
    // or the source filesystem (ZFS can't operate on tmpfs).
    //
    // Mode-to-provider mapping:
    //   git_worktree → git (Git provider handles worktrees on any filesystem)
    //   overlay      → agentharborfs (AgentHarborFS FUSE branch directory model)
    //   snapshot     → auto (let ZFS/Btrfs auto-detection work)
    //   cow-overlay  → auto (ZFS/Btrfs or AgentHarborFS auto-detection)
    let fs_snapshots = match working_copy_mode {
        "git_worktree" => Some("git"),
        "overlay" => Some("agentharborfs"),
        _ => None, // Use auto-detection for snapshot and other modes
    };

    // Find the ah binary using the same logic as agent_executor
    let ah_path = ah_core::agent_executor::ah_full_path().map_err(|e| {
        anyhow::anyhow!(
            "Failed to find 'ah' binary for workspace provisioning: {}",
            e
        )
    })?;

    // Build the branch-create command (M17: supersedes `agent workspace prepare`)
    let mut cmd = tokio::process::Command::new(&ah_path);
    cmd.env("AH_BRANCH_EPHEMERAL_OWNER", "1")
        .arg("branch")
        .arg("create")
        .arg("--json")
        .arg("--working-copy")
        .arg(cli_mode)
        .arg("--cwd")
        .arg(source_path);

    if let Some(provider) = fs_snapshots {
        cmd.arg("--fs-snapshots").arg(provider);
    }

    tracing::debug!("Executing workspace prepare: {:?}", cmd);

    // Execute and capture output
    let output = cmd
        .output()
        .await
        .map_err(|e| anyhow::anyhow!("Failed to execute workspace prepare command: {}", e))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(anyhow::anyhow!(
            "Workspace prepare failed: {}",
            stderr.trim()
        ));
    }

    // Parse JSON output using the shared WorkspacePrepareOutput type
    let stdout = String::from_utf8(output.stdout)
        .map_err(|e| anyhow::anyhow!("Invalid UTF-8 in workspace prepare output: {}", e))?;

    let workspace_output: WorkspacePrepareOutput = serde_json::from_str(&stdout)
        .map_err(|e| anyhow::anyhow!("Failed to parse workspace prepare JSON: {}", e))?;

    tracing::info!(
        "Provisioned workspace at: {} (mode: {}, provider: {})",
        workspace_output.exec_path.display(),
        workspace_output.working_copy,
        workspace_output.provider
    );

    Ok(Some(ProvisionedWorkspace {
        exec_path: workspace_output.exec_path,
        working_copy: workspace_output.working_copy,
        provider: workspace_output.provider,
    }))
}
use tracing::warn;
use uuid::Uuid;

/// Options configuring scenario playback for the mock REST server.
#[derive(Debug, Clone)]
pub struct ScenarioPlaybackOptions {
    pub scenario_files: Vec<PathBuf>,
    pub speed_multiplier: f64,
    /// Optional linger (seconds) to keep connections open after timeline finishes.
    pub linger_after_timeline_secs: Option<f64>,
    /// Optional symbol table for scenario rule evaluation.
    pub symbols: Option<SymbolTable>,
}

impl ScenarioPlaybackOptions {
    pub fn with_files(files: Vec<PathBuf>) -> Self {
        Self {
            scenario_files: files,
            ..Default::default()
        }
    }
}

impl Default for ScenarioPlaybackOptions {
    fn default() -> Self {
        Self {
            scenario_files: Vec::new(),
            speed_multiplier: 1.0,
            linger_after_timeline_secs: None,
            symbols: None,
        }
    }
}

/// Dependency wiring for the mock REST server.
pub struct MockServerDependencies {
    state: AppState,
    pub mock_control_state: MockControlState,
}

impl MockServerDependencies {
    pub async fn new(config: ServerConfig) -> Result<Self> {
        Self::with_options(config, ScenarioPlaybackOptions::default()).await
    }

    pub async fn with_options(
        config: ServerConfig,
        options: ScenarioPlaybackOptions,
    ) -> Result<Self> {
        let db = Arc::new(Database::open_in_memory().await?);
        // The capability registry: the step capabilities and the connector
        // capabilities, with the tiers the served connectors give them
        // (Department-SaaS-Connectors.md § "The connector entries of the
        // registry"). A failure stops the server rather than leaving it with
        // the step capabilities alone.
        let capability_registry =
            crate::handlers::connector_catalog::load_capability_registry().await?;

        let mock_control_state = MockControlState::new();
        let session_store: Arc<dyn SessionStore> = if options.scenario_files.is_empty() {
            Arc::new(MockControlSessionStore::new(
                mock_control_state.clone(),
                config.deployment_mode,
                Arc::clone(&db),
            ))
        } else {
            let sources = options
                .scenario_files
                .iter()
                .map(|path| {
                    if path.is_dir() {
                        ScenarioSource::Directory(path.clone())
                    } else {
                        ScenarioSource::File(path.clone())
                    }
                })
                .collect::<Vec<_>>();
            let symbols = options
                .symbols
                .clone()
                .unwrap_or_else(|| SymbolTable::from_env_var("AH_SCENARIO_DEFINES"));
            match ScenarioLoader::from_sources_with_symbols(sources, symbols) {
                Ok(loader) => {
                    let store = ScenarioSessionStore::new(
                        loader,
                        options.speed_multiplier,
                        options.linger_after_timeline_secs,
                        // Same `Arc<Database>` that becomes `AppState::db`: the
                        // scenario store needs it for the durable session-delivery
                        // inbox its session-bound endpoints require.
                        Arc::clone(&db),
                    )?;
                    // A fleet scenario plays from now, on the clock
                    // `GET /__mock__/state` reports.
                    store.start_fleets(mock_control_state.fleet_clock());
                    Arc::new(store)
                }
                Err(err) => {
                    tracing::warn!(
                        "Falling back to in-memory session store; failed to load scenarios: {err}"
                    );
                    Arc::new(MockControlSessionStore::new(
                        mock_control_state.clone(),
                        config.deployment_mode,
                        Arc::clone(&db),
                    ))
                }
            }
        };

        let token_cipher = Arc::new(ah_bot_manager::TokenCipher::generate());
        let data_key_manager = Arc::new(ah_bot_manager::TenantDataKeyManager::new(
            Arc::clone(&db),
            Arc::clone(&token_cipher),
        ));
        let channel_store: Arc<dyn ah_bot_manager::ChannelStore> = Arc::new(
            ah_bot_manager::DbChannelStore::new(Arc::clone(&db), Arc::clone(&data_key_manager)),
        );
        let background_channel_store = Arc::clone(&channel_store);
        let channel_router =
            crate::dependencies::build_initial_channel_router_from_store(channel_store.as_ref())
                .await;
        let branch_maintenance_tracked_refs = std::sync::Arc::new(
            config
                .starting_point
                .as_ref()
                .and_then(|starting_point| starting_point.tracked_refs.clone())
                .unwrap_or_default(),
        );
        let db_for_m2 = Arc::clone(&db);
        // Org-Context M3: the mock/E2E AppState installs the production
        // header-free `DefaultGranteeResolver` (principal + workspace org.toml).
        // A test that needs a specific caller role / grantee authority injects a
        // `StubGranteeResolver` via `MockServerDependencies::with_grantee_resolver`.
        let grantee_resolver: Arc<dyn crate::grantee_resolver::GranteeResolver> = Arc::new(
            crate::grantee_resolver::DefaultGranteeResolver::new(Arc::clone(&db)),
        );
        // A mock given a credential registry (the `mock_server` binary, for the
        // WebUI e2e of the Credentials page, Account-Limits-Dashboard AL7)
        // serves it through the production provider; otherwise the in-memory
        // test double, which tests seed themselves.
        let credentials =
            crate::registry_credentials_provider::provider_for(&config, &db).or_else(|| {
                Some(
                    Arc::new(crate::credentials_provider::InMemoryCredentialsProvider::new())
                        as Arc<dyn crate::credentials_provider::CredentialsProvider>,
                )
            });
        // A server with a recordings directory writes it through a registry,
        // which keeps the recording summaries the session list reads
        // (`crate::recording_summaries`), as `dependencies.rs` wires it.
        let ahr_event_writers = config.recordings_dir.as_ref().map(|recordings_dir| {
            Arc::new(crate::ahr_events::AhrEventWriterRegistry::new(
                recordings_dir.clone(),
                config.event_storage_policy,
            ))
        });
        let state = AppState {
            db,
            background_db: Arc::clone(&db_for_m2),
            badge_service_pool: None,
            voice_rings: crate::voice_engine::VoiceCalls::new(&config.voice_call),
            voice_endpoints: std::sync::Arc::new(crate::voice_endpoints::VoiceEndpoints::default()),
            config,
            chat_history_keys: crate::state::unconfigured_chat_history_keys(),
            session_index: Default::default(),
            marketplace_catalog: Arc::new(crate::state::MarketplaceCatalogState::new()),
            canvas_replay: Arc::new(crate::handlers::canvas_replay::CanvasReplayStore::new()),
            credentials,
            session_store: session_store.clone(),
            background_session_store: Arc::clone(&session_store),
            agentharborfs_snapshots: Arc::new(
                crate::agentharborfs_snapshots::AgentHarborFsSnapshotService::new(),
            ),
            task_controller: Some(Arc::new(MockTaskController::with_terminal_bridge(
                mock_control_state.terminal_bridge(),
            ))),
            agent_catalog: Arc::new(ah_core::agent_catalog::RemoteAgentCatalog::default_catalog()),
            mock_control_state: Some(mock_control_state.clone()),
            starting_point_provider: None,
            starting_point_ownership: std::sync::Arc::new(
                crate::state::StartingPointOwnershipRegistry::new(),
            ),
            branch_maintenance_service: None,
            branch_maintenance_tracked_refs,
            branch_maintenance_shutdown_tx: std::sync::Arc::new(std::sync::Mutex::new(None)),
            host_registry: Arc::new(
                crate::fleet_assignment::DynamicHostRegistry::with_standard_hosts(),
            ),
            enrollment_service: Some(crate::enrollment::EnrollmentService::new_for_tests(
                Arc::clone(&db_for_m2),
            )),
            sandbox_host_capacity: Arc::new(
                crate::sandbox_defaults::SystemSandboxHostCapacityProvider,
            ),
            server_port: None,
            ahr_event_writers,
            tray_metrics: None,
            fleet_balance: None,
            fleet_remedy_events: Default::default(),
            multi_server_tray: None,
            servers_catalog_observer: None,
            task_context_files: std::sync::Arc::new(crate::state::TaskContextFileRegistry::new()),
            pdf_renderer: None,
            browser_hosts: None,
            direct_sessions: Arc::default(),
            handoff_hosts: Arc::default(),
            onboarding: None,
            daemon_channels: Default::default(),
            session_presence: Default::default(),
            sdk_tokens: Arc::new(crate::sdk_auth::SdkTokenIssuer::new_ephemeral()),
            session_listener: Default::default(),
            session_exporters: Arc::default(),
            ui_auth: Default::default(),
            data_access: Default::default(),
            person_credentials: Default::default(),
            approval_front_end_challenges: Default::default(),
            approval_surface_hosts: Default::default(),
            editor_windows: Arc::new(crate::state::EditorWindowRegistry::new()),
            workspace_events: Default::default(),
            side_effects: Default::default(),
            cache_warmth: Default::default(),
            proxy_usage: Default::default(),
            plan_worth: Default::default(),
            watch_limits: Default::default(),
            context_asks: Default::default(),
            account_switches: Default::default(),
            reconnect_window: Default::default(),
            checkpoint_liveness: Default::default(),
            upgrade_marks: Default::default(),
            inbox: Default::default(),
            voice_always_on: Arc::new(crate::state::VoiceAlwaysOnStore::new()),
            voice_calls: Arc::new(crate::state::VoiceCallStore::new()),
            manager_thinking_assistants: Arc::new(
                crate::state::ManagerThinkingAssistantStore::new(),
            ),
            hosted_platform: Arc::new(crate::state::HostedPlatformStore::new()),
            channel_router,
            channel_store,
            background_channel_store,
            data_key_manager,
            platform_telegram_client: None,
            chat_bindings: Arc::new(ah_bot_manager::ChatBindingStore::new(Arc::clone(
                &db_for_m2,
            ))),
            background_chat_bindings: Arc::new(ah_bot_manager::ChatBindingStore::new(Arc::clone(
                &db_for_m2,
            ))),
            chat_room_bindings: Arc::new(ah_bot_manager::ChatRoomBindingStore::new(Arc::clone(
                &db_for_m2,
            ))),
            background_chat_room_bindings: Arc::new(ah_bot_manager::ChatRoomBindingStore::new(
                Arc::clone(&db_for_m2),
            )),
            chat_workspace_access: None,
            chat_workspace_list: None,
            chat_picker_state: crate::channel_inbound::PickerState::new(),
            chat_attention_classifier: None,
            chat_rbac_policy: Some(Arc::new(crate::chat_rbac::ChatRbacPolicy::new(
                ah_bot_manager::ChatRbacStore::new(Arc::clone(&db_for_m2)),
            ))),
            chat_rbac_store: Arc::new(ah_bot_manager::ChatRbacStore::new(Arc::clone(&db_for_m2))),
            chat_roles_lookup: None,
            start_token_signer: Arc::new(
                ah_bot_manager::StartTokenSigner::generate().expect("generate start-token signer"),
            ),
            start_token_seen: Arc::new(ah_bot_manager::DbJtiSeenSet::new(Arc::clone(&db_for_m2))),
            webhook_inboxes: Arc::new(ah_bot_manager::WebhookInboxRegistry::new()),
            telegram_api_per_row: None,
            channel_change_notifier: Arc::new(ah_bot_manager::LocalBroadcast::new()),
            chat_org_installs: Arc::new(ah_bot_manager::ChatOrgInstallStore::new(Arc::clone(
                &db_for_m2,
            ))),
            slack_dispatcher: None,
            slack_api_per_row: None,
            chat_project_bindings: Arc::new(ah_bot_manager::ChatProjectBindingStore::new(
                Arc::clone(&db_for_m2),
            )),
            chat_webhook_deliveries: Arc::new(ah_bot_manager::ChatWebhookDeliveryStore::new(
                Arc::clone(&db_for_m2),
            )),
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
                    std::sync::Arc::clone(&db_for_m2),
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
            // Notification-Routing A.1: mock deps don't expose the
            // store; tests that exercise the notification-routes
            // surface use `DefaultServerDependencies` against a
            // per-test sqlite file.
            notification_routes: None,
            // Notification-Routing A.2: mock deps run without sinks;
            // tests that exercise inbox publish/list/ack flows should
            // use `DefaultServerDependencies` against a per-test sqlite
            // file (which builds the registry with the WebUiInboxSink).
            notification_sinks: ah_notification_routing::SinkRegistry::new(),
            // Notification-Routing A.3: no resolver in mock deps; mirrors
            // the `None` store above.  Resolver-dependent tests use the
            // default deps path.
            notification_resolver: None,
            notification_webpush: None,
            notification_screens: Default::default(),
            notification_screen_hub: Default::default(),
            notification_awaiters: std::sync::Arc::new(
                ah_notification_routing::PendingAwaitRegistry::new(),
            ),
            // AMPA v1.1 E.2 — empty manifest store; tests can
            // register fake manifests via
            // `state.ampa_manifest_store.register(...)`.
            ampa_manifest_store: ah_ampa_placement::ManifestStore::new(),
            // Phase F.4: session runtime is `None` in mock dependencies.
            // Tests that need to drive the terminate path wire a
            // `SessionManager` via `AppState` mutation post-boot.
            delegated_agent_session_runtime: None,
            // Executor-Enrollment M14/M15 — see `dependencies.rs` for
            // the rationale; mock deps use the tight-for-tests
            // presence config so the heartbeat ticker doesn't pin the
            // CPU during long-running mock-flavored test suites.
            executor_presence: std::sync::Arc::new(
                crate::executor_presence::ExecutorPresenceRegistry::new(
                    crate::executor_presence::PresenceConfig::tight_for_tests(),
                ),
            ),
            executor_session_router: None,
            // LR1 default: a `MockActivator` so integration tests that
            // exercise the activation path can observe the calls
            // without an extra setup step. Tests that want a custom
            // observer can swap in their own `MockActivator` (or a
            // bespoke `ServiceActivator`) via direct `AppState`
            // mutation after `into_state()`.
            executor_activator: std::sync::Arc::new(crate::service_activator::MockActivator::new()),
            // Tight default for mock-flavor tests: short enough that
            // the timeout path completes inside a test's deadline
            // without slowing happy-path tests appreciably.
            executor_activation_wait: std::time::Duration::from_millis(500),
            // Phase F.10: outbound transport + audit writer are `None`
            // in mock dependencies; tests inject as needed.
            delegated_agent_outbound_transport: None,
            delegated_agent_outbound_audit_writer: None,
            // Phase S.4: scheduled-tasks wakeup channel is `None` in
            // mock dependencies; the test path doesn't spawn a Runner.
            // Tests that need to exercise the wake-up path inject a
            // sender via post-construction `AppState` mutation.
            cost_budget_notifier: None,
            suggestion_notifier: None,
            // Session-Sharing M11: OSS default = no metering / no enforced-SSO.
            share_meter: None,
            grantee_sso_gate: None,
            switch_os: None,
            scheduled_tasks_wakeup_tx: None,
            practice_resources: Default::default(),
            scheduled_tasks_clock: std::sync::Arc::new(
                ah_scheduled_tasks_runtime::SystemClock::new(),
            ),
            scheduled_tasks_shutdown_tx: std::sync::Arc::new(std::sync::Mutex::new(None)),
            // LR3: tests that exercise the `/vm-sessions/launch`
            // handler inject a `StubVmSessionLauncher` via post-build
            // mutation.  Default is the unconfigured launcher so
            // unrelated tests don't accidentally exercise the launch
            // path.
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
            grantee_resolver,
            capability_registry: std::sync::Arc::new(capability_registry),
        };
        // The inbox follows the store's events, as a server's does, so its
        // feed moves when a scenario parks or releases a session.
        state.inbox.watch_store(&state.session_store);
        // The recording summaries the session list reads, kept as a server
        // keeps them; the backfill task ends with the test's runtime.
        crate::recording_summaries::start(&state);

        Ok(Self {
            state,
            mock_control_state,
        })
    }

    /// Override the grantee/authority resolver (org-context M3 test injection
    /// point). Tests install a [`crate::grantee_resolver::StubGranteeResolver`]
    /// to assert authority-dependent behavior without any request header.
    pub fn with_grantee_resolver(
        mut self,
        resolver: Arc<dyn crate::grantee_resolver::GranteeResolver>,
    ) -> Self {
        self.state.grantee_resolver = resolver;
        self
    }

    pub fn into_state(self) -> AppState {
        self.state
    }
}

#[derive(Default)]
struct MockTaskController {
    // Track injected prompts/bytes per session for test diagnostics
    injected_messages: tokio::sync::Mutex<std::collections::HashMap<String, Vec<Vec<u8>>>>,
    /// Shared live-terminal (M8) bridge: PTY fan-out for `subscribe_pty` and the
    /// capture sink for terminal-WS input. When present (mock server path), it is
    /// the same bridge the `/__mock__/push-pty` and `/__mock__/terminal-input`
    /// endpoints use, so the E2E can feed output and verify input round-trips.
    terminal_bridge: Option<std::sync::Arc<crate::mock_control::MockTerminalBridge>>,
}

impl MockTaskController {
    fn with_terminal_bridge(
        bridge: std::sync::Arc<crate::mock_control::MockTerminalBridge>,
    ) -> Self {
        Self {
            injected_messages: tokio::sync::Mutex::new(std::collections::HashMap::new()),
            terminal_bridge: Some(bridge),
        }
    }
}

#[async_trait]
impl TaskController for MockTaskController {
    async fn stop_task(&self, _session_id: &str) -> anyhow::Result<()> {
        Ok(())
    }

    async fn pause_task(&self, _session_id: &str) -> anyhow::Result<()> {
        Ok(())
    }

    async fn resume_task(&self, _session_id: &str) -> anyhow::Result<()> {
        Ok(())
    }

    async fn inject_message(&self, session_id: &str, message: &str) -> anyhow::Result<()> {
        let mut guard = self.injected_messages.lock().await;
        guard
            .entry(session_id.to_string())
            .or_default()
            .push(message.as_bytes().to_vec());
        Ok(())
    }

    async fn structured_prompt_ready(&self, _session_id: &str) -> bool {
        true
    }

    async fn send_prompt(
        &self,
        session_id: &str,
        message: &str,
    ) -> Result<(), ah_core::structured_prompt::StructuredPromptDeliveryError> {
        let mut guard = self.injected_messages.lock().await;
        guard
            .entry(session_id.to_string())
            .or_default()
            .push(message.as_bytes().to_vec());
        Ok(())
    }

    async fn inject_bytes(&self, session_id: &str, bytes: &[u8]) -> anyhow::Result<()> {
        {
            let mut guard = self.injected_messages.lock().await;
            guard.entry(session_id.to_string()).or_default().push(bytes.to_vec());
        }
        if let Some(bridge) = &self.terminal_bridge {
            bridge.record_bytes(session_id, bytes).await;
        }
        Ok(())
    }

    async fn inject_resize(&self, session_id: &str, cols: u16, rows: u16) -> anyhow::Result<()> {
        if let Some(bridge) = &self.terminal_bridge {
            bridge.record_resize(session_id, cols, rows).await;
        }
        Ok(())
    }

    async fn subscribe_pty(
        &self,
        session_id: &str,
    ) -> anyhow::Result<(
        Vec<ah_core::task_manager_wire::TaskManagerMessage>,
        tokio::sync::broadcast::Receiver<ah_core::task_manager_wire::TaskManagerMessage>,
    )> {
        match &self.terminal_bridge {
            Some(bridge) => Ok(bridge.subscribe_pty(session_id).await),
            None => Err(anyhow::anyhow!("mock terminal bridge not configured")),
        }
    }

    async fn session_socket_path(
        &self,
        _session_id: &str,
    ) -> anyhow::Result<Option<std::path::PathBuf>> {
        Ok(None)
    }
}

/// ScenarioSessionStore with optimized concurrency.
///
/// Uses DashMap for per-session fine-grained locking, eliminating the
/// dual-RwLock acquisition pattern that previously caused contention.
/// Sessions and broadcasters are now co-located for single-lock access.
#[derive(Clone)]
struct ScenarioSessionStore {
    inner: Arc<ScenarioSessionStoreInner>,
}

/// Inner state using DashMap for lock-free concurrent access.
struct ScenarioSessionStoreInner {
    /// Combined session and broadcaster storage for single-lock access.
    /// Using DashMap eliminates the dual-RwLock acquisition pattern.
    sessions: DashMap<String, ScenarioSessionWithBroadcaster>,
    scenarios: Vec<ScenarioRecord>,
    /// The fleet scenarios among the sources (`specs/Scenario-Format.md`
    /// § Fleet scenarios), each played on its own clock by
    /// [`ScenarioSessionStore::start_fleets`].
    fleets: Vec<ah_scenario_format::FleetScenarioRecord>,
    /// The lifecycle feed of the sessions this store plays
    /// (`GET /api/v1/session-lifecycle/events`), so a front-end following a
    /// scenario-backed mock sees sessions appear, change and go (FES-M1).
    lifecycle: crate::session_lifecycle::SessionLifecycleJournal,
    /// Who sees every event this store plays, as a server's session store
    /// reports them ([`SessionStore::add_event_observer`]): the inbox tracker,
    /// so the inbox feed (`GET /api/v1/inbox/events`) of a scenario-backed
    /// mock moves as a server's does.
    observers: std::sync::Mutex<Vec<Arc<dyn crate::models::SessionEventObserver>>>,
    speed_multiplier: f64,
    linger_after_timeline_secs: Option<f64>,
    /// Bridge to the surrounding `AppState`'s database, giving this store the
    /// durable session-delivery inbox that session-bound delivery requires and
    /// the `sessions.status` reconciliation that makes the inbox's resume
    /// reservations visible to [`SessionStore::get_session`].
    ///
    /// Session *visibility* stays owned by the [`DashMap`] above: it is what
    /// pairs each session with its scenario playback task and its broadcaster,
    /// and swapping in a `DatabaseSessionStore` wholesale would discard both.
    /// Only `status` crosses into SQL. See [`crate::session_status_mirror`].
    durable: DurableSessionStatusMirror,
}

/// Combined session data with its broadcast channel.
/// Co-location eliminates dual-lock acquisition in push_event().
struct ScenarioSessionWithBroadcaster {
    session: ScenarioSession,
    broadcaster: broadcast::Sender<SessionEvent>,
}

struct ScenarioSession {
    internal: InternalSession,
    events: Vec<SessionEvent>,
    logs: Vec<LogEntry>,
    tool_counter: u64,
    active_tool: Option<ActiveTool>,
}

struct ActiveTool {
    execution_id: String,
}

#[async_trait::async_trait]
impl ah_local_db::session_git_state::Store for ScenarioSessionStore {
    async fn inspection_load(&self, id: &str) -> anyhow::Result<Option<String>> {
        self.inner.durable.inspection_load(id).await
    }
    async fn inspection_cas(
        &self,
        id: &str,
        expected: Option<&str>,
        value: &str,
    ) -> anyhow::Result<bool> {
        self.inner.durable.inspection_cas(id, expected, value).await
    }
}

#[async_trait]
impl SessionStore for ScenarioSessionStore {
    fn add_event_observer(&self, observer: Arc<dyn crate::models::SessionEventObserver>) -> bool {
        if let Ok(mut observers) = self.inner.observers.lock() {
            observers.push(observer);
            true
        } else {
            false
        }
    }

    async fn publish_recorder_terminal_status(
        &self,
        id: &str,
        status: ah_rest_api_contract::SessionStatus,
    ) -> anyhow::Result<()> {
        anyhow::ensure!(
            status.is_terminal(),
            "recorder publication requires terminal status"
        );
        let mut terminal = self
            .get_session(id)
            .await?
            .ok_or_else(|| anyhow::anyhow!("unknown session {id}"))?
            .session;
        if terminal.status.is_terminal() {
            return Ok(());
        }
        terminal.status = status;
        crate::session_git::record_session(self, &terminal).await;
        let status = self.inner.durable.publish_recorder_terminal_status(&terminal).await?;
        if let Some(mut entry) = self.inner.sessions.get_mut(id) {
            let session = &mut entry.session.internal;
            if !session.session.status.is_terminal() {
                session.session.status = status;
                session.session.ended_at = Some(Utc::now());
                session.touch();
            }
        }
        Ok(())
    }

    // The scenario mock server runs against a real (in-memory) database, so it
    // owns a real durable session-delivery inbox. Session-Lifecycle makes that
    // inbox a *precondition* of session-bound delivery: without these
    // accessors, `POST /tasks/{id}/feedback/{fid}/respond`,
    // `POST /sessions/{id}/prompt` and the suggestion-approval path all fail
    // closed with `501 Not Implemented`. That 501 is a harness capability gap,
    // not a product limitation (`DatabaseSessionStore` always returns `Some`),
    // so the fix belongs here — never in a "no inbox -> record directly"
    // fallback, which would reopen the non-atomic finalization hole
    // `specs/Session-Lifecycle.md:115` and
    // `milestones/Session-Lifecycle.milestones.org:92` exist to close.
    fn session_delivery_pool(&self) -> Option<sqlx::AnyPool> {
        self.inner.durable.session_delivery_pool()
    }

    fn session_delivery_store(
        &self,
        org_id: &str,
    ) -> Option<ah_local_db::SessionDeliveryStore<'_>> {
        self.inner.durable.session_delivery_store(org_id)
    }

    fn session_delivery_worker_store(&self) -> Option<ah_local_db::SessionDeliveryStore<'_>> {
        self.inner.durable.session_delivery_worker_store()
    }

    async fn create_session(&self, request: &CreateTaskRequest) -> anyhow::Result<Vec<String>> {
        let mut session_ids = Vec::new();
        let now = Utc::now();
        let now_ms = now.timestamp_millis() as u64;

        for agent_config in &request.agents {
            for instance in 0..agent_config.count {
                let session_id = if request.agents.len() == 1 && agent_config.count == 1 {
                    uuid::Uuid::new_v4().to_string()
                } else if agent_config.count == 1 {
                    let agent_index =
                        request.agents.iter().position(|a| a == agent_config).unwrap();
                    format!("{}-{}", uuid::Uuid::new_v4(), agent_index)
                } else {
                    let agent_index =
                        request.agents.iter().position(|a| a == agent_config).unwrap();
                    format!("{}-{}-{}", uuid::Uuid::new_v4(), agent_index, instance)
                };

                let session = Session {
                    cost: None,
                    id: session_id.clone(),
                    org_id: request.org_id.clone(),
                    project_id: request.project_id.clone(),
                    task: TaskInfo {
                        prompt: request.prompt.clone(),
                        attachments: HashMap::new(),
                        labels: request.labels.clone(),
                    },
                    agent: agent_config.clone(),
                    runtime: request.runtime.clone(),
                    workspace: WorkspaceInfo {
                        branch_id: None,
                        continuous_snapshots: Some(
                            crate::auto_snapshot::requested_continuous_snapshots("git"),
                        ),
                        transport: None,
                        snapshot_provider: "git".to_string(),
                        snapshot_preference: request
                            .workspace
                            .as_ref()
                            .map(|workspace| workspace.snapshot_preference.clone())
                            .unwrap_or_default(),
                        // Prefer the request's workspace_path so downstream
                        // endpoints (fs-snapshots, moments, seek) get an
                        // absolute path. The old literal "/tmp/workspace"
                        // fallback is not absolute on Windows and made every
                        // /sessions/{id}/fs-snapshots call 400 with
                        // "workspace path '/tmp/workspace' must be absolute"
                        // even when the client passed a real absolute path
                        // in POST /tasks.
                        mount_path: request
                            .workspace_path
                            .clone()
                            .unwrap_or_else(|| "/tmp/workspace".to_string()),
                        host: None,
                        devcontainer_details: None,

                        bound_clone: None,
                    },
                    vcs: VcsInfo {
                        repo_url: request.repo.url.as_ref().map(|u| u.to_string()),
                        branch: request.repo.branch.clone(),
                        commit: request.repo.commit.clone(),
                    },
                    sandbox: request.sandbox.clone(),
                    llm_provider: request.llm_provider.clone(),
                    status: SessionStatus::Queued,
                    created_at: now,
                    updated_at: now,
                    started_at: None,
                    ended_at: None,
                    parent_session_ids: vec![],
                    continues_from: None,
                    forked_from: None,
                    agentharborfs_branch_id: None,
                    base_snapshot: None,
                    starting_point_selection: None,
                    starting_point_fallback_reason: None,
                    head_snapshot: None,
                    activity: Default::default(),
                    description: None,
                    handle: None,
                    withheld: Vec::new(),
                    manager: None,
                    links: SessionLinks {
                        self_link: format!("/api/v1/sessions/{}", session_id),
                        events: format!("/api/v1/sessions/{}/events", session_id),
                        logs: format!("/api/v1/sessions/{}/logs", session_id),
                    },
                    priority: request.priority.unwrap_or_default(),
                    origin_front_end: request.origin_front_end.clone().unwrap_or_default(),
                    allowed_tools: request.allowed_tools.clone(),
                };

                let internal_session = InternalSession {
                    created_from_request: true,
                    extensions_request: crate::models::StoredExtensionsRequest::from_task_request(
                        request.extensions.as_ref(),
                    ),
                    manager_request: None,
                    provisioned_workspace_cleanup: None,
                    session,
                    logs: vec![],
                    events: vec![SessionEvent::status(SessionStatus::Queued, now_ms)],
                    observed_timeline: None,
                    output: None,
                    fleet_assignment: None,
                    completion_criteria: None,
                };

                let (tx, _) = broadcast::channel(128);
                tx.send(SessionEvent::status(SessionStatus::Queued, now_ms)).ok();

                // Single DashMap insert (no dual-lock acquisition)
                let created = internal_session.session.clone();
                self.inner.sessions.insert(
                    session_id.clone(),
                    ScenarioSessionWithBroadcaster {
                        session: ScenarioSession {
                            internal: internal_session,
                            events: vec![],
                            logs: vec![],
                            tool_counter: 0,
                            active_tool: None,
                        },
                        broadcaster: tx,
                    },
                );
                self.inner.lifecycle.session_created(&created, Some(None));

                // Select the best-matching scenario based on Levenshtein distance
                // between the request prompt and each scenario's initial prompt.
                // Falls back to the first loaded scenario when no prompt matches.
                if !self.inner.scenarios.is_empty() {
                    let matcher = ScenarioMatcher::new(&self.inner.scenarios);
                    let scenario = matcher
                        .best_match(&request.prompt)
                        .map(|m| m.scenario.clone())
                        .unwrap_or_else(|| self.inner.scenarios[0].scenario.clone());
                    self.spawn_playback(session_id.clone(), scenario);
                }

                session_ids.push(session_id);
            }
        }

        Ok(session_ids)
    }

    async fn get_session(&self, session_id: &str) -> anyhow::Result<Option<InternalSession>> {
        // DashMap provides lock-free read access. Clone out (dropping the guard)
        // before any await: the reconciliation below hits the database.
        let Some(mut internal) =
            self.inner.sessions.get(session_id).map(|e| e.session.internal.clone())
        else {
            return Ok(None);
        };

        // This read is the delivery router's and the resume materializer's
        // routing authority, so it has to report a resume the durable inbox
        // reserved directly in SQL. See [`crate::session_status_mirror`].
        //
        // Adoption is deliberately narrower than the mock control store's:
        // there, every status transition arrives through `update_session`, so a
        // difference can only mean SQL is ahead. Here, scenario timeline
        // playback drives `status` from a spawned task (`spawn_playback`) whose
        // write-through races `create_task`'s session-row UPSERT
        // (`handlers/tasks.rs`, "Create minimal session record in the
        // database", `ON CONFLICT(id) DO UPDATE SET ... status =
        // excluded.status`). That UPSERT can therefore legitimately put a stale
        // `queued` in SQL just after playback advanced the session, and adopting
        // it would drag the cache backwards and broadcast a bogus status event.
        //
        // What SQL *does* unambiguously own is the resume window: the inbox
        // writes `status = 'resuming'` when it reserves, and
        // `status = 'running' WHERE status = 'resuming'` when it activates.
        // Neither value is ever produced by playback's reservation-free path, so
        // restricting adoption to "either side says `Resuming`" takes exactly
        // the inbox's two writes and nothing else.
        if let Some(persisted) = self
            .inner
            .durable
            .persisted_status(session_id, internal.session.org_id.as_deref())
            .await
        {
            let inside_resume_window = persisted == SessionStatus::Resuming
                || internal.session.status == SessionStatus::Resuming;
            if persisted != internal.session.status && inside_resume_window {
                // Adopt it into the cache too, so every other read path
                // (listings, SSE subscribers) agrees with this one.
                self.adopt_persisted_status(session_id, persisted.clone())?;
                internal.session.status = persisted;
            }
        }

        Ok(Some(internal))
    }

    async fn update_session(
        &self,
        session_id: &str,
        session: &InternalSession,
    ) -> anyhow::Result<()> {
        // Every persisted write is a mutation, so stamp `updated_at` here: this
        // is the single choke point that all status transitions, workspace
        // metadata edits and executor progress updates funnel through.
        let mut stamped = session.clone();
        stamped.touch();
        let session = &stamped;
        // Update session data
        let mut previous = None;
        if let Some(mut entry) = self.inner.sessions.get_mut(session_id) {
            previous = Some(entry.session.internal.session.status.clone());
            entry.session.internal = session.clone();
            entry.session.events = Vec::new();
            entry.session.logs = Vec::new();
            entry.session.tool_counter = 0;
            entry.session.active_tool = None;
        }

        // Mirror the status into the durable row. `sessions.status` is what the
        // durable inbox reads to decide live-vs-dormant routing
        // (`SessionDeliveryOperation::enqueued_status`), so a cache-only status
        // update would route delivery on a status the session already left.
        self.inner.durable.persist_status(session_id, &session.session).await;
        self.inner
            .lifecycle
            .session_updated(&session.session, previous.as_ref(), Some(None));

        self.push_event(
            session_id,
            SessionEvent::status(
                session.session.status.clone(),
                Utc::now().timestamp_millis() as u64,
            ),
        )
    }

    async fn delete_session(&self, session_id: &str) -> anyhow::Result<()> {
        // Single DashMap remove (session and broadcaster are co-located)
        let removed = self.inner.sessions.remove(session_id);
        self.inner.lifecycle.session_removed(
            session_id,
            removed.as_ref().map(|(_, entry)| &entry.session.internal.session),
            None,
            Some(None),
        );
        Ok(())
    }

    fn session_lifecycle(&self) -> Option<crate::session_lifecycle::SessionLifecycleJournal> {
        Some(self.inner.lifecycle.clone())
    }

    async fn list_sessions(&self, filters: &FilterQuery) -> anyhow::Result<Vec<Session>> {
        // Collect sessions from DashMap
        let mut items: Vec<Session> = self
            .inner
            .sessions
            .iter()
            .map(|entry| entry.session.internal.session.clone())
            .collect();

        if let Some(status) = &filters.status {
            items.retain(|session| {
                ah_rest_api_contract::session_status_filter_matches(status, &session.status)
            });
        }

        Ok(items)
    }

    async fn add_session_event(&self, session_id: &str, event: SessionEvent) -> anyhow::Result<()> {
        self.push_event(session_id, event.clone())?;

        if auto_snapshot::should_snapshot(&event) {
            if let Some(session) = self.get_session(session_id).await? {
                match auto_snapshot::create_snapshot(&session.session, session.creator(), &event)
                    .await
                {
                    Ok(Some(diff_event)) => {
                        self.push_event(session_id, diff_event)?;
                    }
                    Ok(None) => {}
                    Err(err) => {
                        // `{:#}` rather than `%err`; see `models::add_session_event`.
                        warn!(error = format!("{err:#}"), "auto snapshot creation failed");
                    }
                }
            }
        }

        Ok(())
    }

    async fn add_session_log(&self, session_id: &str, log: LogEntry) -> anyhow::Result<()> {
        // Single DashMap access for both session update and broadcast
        if let Some(mut entry) = self.inner.sessions.get_mut(session_id) {
            entry.session.logs.push(log.clone());
        }

        self.push_event(
            session_id,
            SessionEvent::log(
                SessionLogLevel::Info,
                log.message.clone(),
                None,
                log.ts.timestamp_millis() as u64,
            ),
        )
    }

    async fn get_session_logs(
        &self,
        session_id: &str,
        _query: &LogQuery,
    ) -> anyhow::Result<Vec<LogEntry>> {
        Ok(self
            .inner
            .sessions
            .get(session_id)
            .map(|e| e.session.logs.clone())
            .unwrap_or_default())
    }

    async fn get_session_events(&self, session_id: &str) -> anyhow::Result<Vec<SessionEvent>> {
        Ok(self
            .inner
            .sessions
            .get(session_id)
            .map(|e| e.session.events.clone())
            .unwrap_or_default())
    }

    async fn subscribe_session_events(
        &self,
        session_id: &str,
    ) -> Option<broadcast::Receiver<SessionEvent>> {
        // DashMap provides lock-free access
        self.inner.sessions.get(session_id).map(|e| e.broadcaster.subscribe())
    }
}
impl ScenarioSessionStore {
    /// Build the scenario playback store.
    ///
    /// `db` must be the same database the surrounding [`AppState`] uses, because
    /// the session rows this store reconciles `status` against and the delivery
    /// journal it exposes are rows in that database.
    fn new(
        loader: ScenarioLoader,
        speed_multiplier: f64,
        linger_after_timeline_secs: Option<f64>,
        db: Arc<Database>,
    ) -> Result<Self> {
        let (scenarios, fleets) = loader.into_parts();
        if scenarios.is_empty() && fleets.is_empty() {
            return Err(anyhow::anyhow!(
                "No scenarios were loaded for the mock REST server"
            ));
        }
        // A fleet's agents are checked before anything plays, so a scenario
        // naming an agent the mock cannot list fails at start-up.
        for fleet in &fleets {
            for session in &fleet.scenario.sessions {
                crate::mock_fleet::fleet_agent(session)
                    .map_err(|error| anyhow::anyhow!("{}: {error}", fleet.path.display()))?;
            }
            for (index, entry) in fleet.scenario.fleet.iter().enumerate() {
                if let ah_scenario_format::FleetEvent::StatusChanged { status, .. } = entry.event()
                {
                    if SessionStatus::from_wire_str(status).is_none() {
                        anyhow::bail!(
                            "{}: fleet event {index} names unknown status {status:?}",
                            fleet.path.display()
                        );
                    }
                }
            }
        }

        Ok(Self {
            inner: Arc::new(ScenarioSessionStoreInner {
                sessions: DashMap::new(),
                scenarios,
                fleets,
                lifecycle: Default::default(),
                observers: Default::default(),
                speed_multiplier,
                linger_after_timeline_secs,
                durable: DurableSessionStatusMirror::new(db, "scenario playback store"),
            }),
        })
    }

    /// Adopt an authoritative persisted status into the cached session and
    /// publish the transition, so SSE subscribers see a resume the durable
    /// inbox performed behind this store's back.
    ///
    /// The `DashMap` guard is dropped before broadcasting: `push_event` takes
    /// the same shard, so holding it across the call would self-deadlock.
    fn adopt_persisted_status(&self, session_id: &str, persisted: SessionStatus) -> Result<()> {
        let adopted = match self.inner.sessions.get_mut(session_id) {
            Some(mut entry) if entry.session.internal.session.status != persisted => {
                entry.session.internal.session.status = persisted.clone();
                true
            }
            _ => false,
        };
        if !adopted {
            return Ok(());
        }
        self.push_event(
            session_id,
            SessionEvent::status(persisted, current_timestamp()),
        )
    }

    fn spawn_playback(&self, session_id: String, scenario: Scenario) {
        let store = self.clone();
        tokio::spawn(async move {
            if let Err(err) = store.playback_loop(session_id.clone(), scenario).await {
                tracing::error!(
                    "Scenario playback failed for session {}: {err:?}",
                    session_id
                );
                let _ = store.push_event(
                    &session_id,
                    SessionEvent::error("Scenario playback failed".into(), current_timestamp()),
                );
            }
        });
    }

    /// Play every fleet scenario among the sources, each on a clock of its
    /// own that starts now (`specs/Scenario-Format.md` § Fleet scenarios).
    /// The last fleet's clock is the one `GET /__mock__/state` reports; a mock
    /// is normally given one fleet.
    fn start_fleets(&self, shared_clock: &crate::mock_fleet::SharedFleetClock) {
        for record in self.inner.fleets.clone() {
            let clock = Arc::new(crate::mock_fleet::FleetClock::start(
                record.scenario.name.clone(),
                self.inner.speed_multiplier,
            ));
            shared_clock.set(Arc::clone(&clock));
            let store = self.clone();
            tokio::spawn(async move {
                if let Err(error) = store.play_fleet(&record.scenario, &clock).await {
                    tracing::error!(
                        fleet = %record.path.display(),
                        "fleet scenario playback failed: {error:#}"
                    );
                }
            });
        }
    }

    /// Play `fleet` on `clock`: each session appears at its time and plays
    /// its own timeline from then; each fleet event applies at its time. A
    /// session's appearance comes before the fleet events of the same
    /// millisecond, so an event at a session's start finds it.
    async fn play_fleet(
        &self,
        fleet: &ah_scenario_format::FleetScenario,
        clock: &crate::mock_fleet::FleetClock,
    ) -> Result<()> {
        use ah_scenario_format::FleetEvent;
        enum Step<'a> {
            Appear(&'a ah_scenario_format::FleetSession),
            Event(&'a FleetEvent),
        }
        let mut steps: Vec<(u64, u8, Step<'_>)> = fleet
            .sessions_in_order()
            .into_iter()
            .map(|(at, session)| (at, 0, Step::Appear(session)))
            .collect();
        steps.extend(
            fleet
                .events_in_order()
                .into_iter()
                // A `sessionStarted` is the appearance above.
                .filter(|entry| !matches!(entry.event(), FleetEvent::SessionStarted { .. }))
                .map(|entry| (entry.at_ms(), 1, Step::Event(entry.event()))),
        );
        steps.sort_by_key(|(at, order, _)| (*at, *order));
        for (at, _, step) in steps {
            sleep(clock.until(at)).await;
            match step {
                Step::Appear(session) => self.fleet_session_appears(&fleet.name, session)?,
                Step::Event(event) => self.apply_fleet_event(event).await?,
            }
        }
        Ok(())
    }

    /// Fleet session `session` appears: listed, announced on the lifecycle
    /// feed, and its timeline played (not a direct session's, whose recording
    /// is its origin machine's).
    fn fleet_session_appears(
        &self,
        fleet_name: &str,
        session: &ah_scenario_format::FleetSession,
    ) -> Result<()> {
        let agent = crate::mock_fleet::fleet_agent(session)?;
        let created = crate::mock_fleet::fleet_session(session, agent);
        let now_ms = current_timestamp();
        let (tx, _) = broadcast::channel(128);
        self.inner.sessions.insert(
            session.id.clone(),
            ScenarioSessionWithBroadcaster {
                session: ScenarioSession {
                    internal: InternalSession {
                        created_from_request: false,
                        extensions_request: None,
                        manager_request: None,
                        provisioned_workspace_cleanup: None,
                        session: created.clone(),
                        logs: vec![],
                        events: vec![SessionEvent::status(SessionStatus::Running, now_ms)],
                        observed_timeline: None,
                        output: None,
                        fleet_assignment: None,
                        completion_criteria: None,
                    },
                    events: vec![],
                    logs: vec![],
                    tool_counter: 0,
                    active_tool: None,
                },
                broadcaster: tx,
            },
        );
        self.inner.lifecycle.session_created(&created, Some(None));
        if !session.direct && !session.timeline.is_empty() {
            self.spawn_playback(
                session.id.clone(),
                Scenario {
                    name: format!("{fleet_name}/{}", session.id),
                    tags: Vec::new(),
                    terminal_ref: None,
                    initial_prompt: None,
                    participants: Vec::new(),
                    repo: None,
                    ah: None,
                    server: None,
                    acp: None,
                    rules: None,
                    fleet: None,
                    timeline: session.timeline.clone(),
                    expect: None,
                },
            );
        }
        Ok(())
    }

    /// Apply one fleet event. An inbox item parks the session on a question
    /// (the events a real agent's park emits); answering it resumes the
    /// session.
    async fn apply_fleet_event(&self, event: &ah_scenario_format::FleetEvent) -> Result<()> {
        use ah_scenario_format::FleetEvent;
        let now_ms = current_timestamp();
        match event {
            FleetEvent::SessionStarted { .. } => Ok(()),
            FleetEvent::StatusChanged { session, status } => {
                let status = SessionStatus::from_wire_str(status)
                    .ok_or_else(|| anyhow::anyhow!("unknown status {status:?}"))?;
                self.update_status(session, status, now_ms).await
            }
            FleetEvent::SessionRemoved { session } => self.delete_session(session).await,
            FleetEvent::InboxItem {
                session,
                kind,
                text,
            } => {
                let request = format!("fleet-{session}-{now_ms}");
                for park in SessionEvent::awaiting_input_pair(
                    request.clone(),
                    AwaitingInputKind::QuestionPending,
                    now_ms,
                ) {
                    self.push_event(session, park)?;
                }
                tracing::debug!(session = %session, kind = %kind, "fleet inbox item");
                self.push_event(
                    session,
                    SessionEvent::agent_question(
                        request,
                        ah_domain_types::SessionAgentQuestionKind::FreeForm,
                        text.clone(),
                        &[],
                        now_ms,
                    ),
                )
            }
            // The answer reaches the session as a person's answer does: as its
            // input, which ends the question's wait (a question outlives its
            // agent's run, so a status alone ends none: `inbox::status_ends_wait`),
            // and the agent runs on. Issue
            // 2026-11-28-a-fleet-scenarios-inboxitemanswered-leaves-the-question-waiting-in-the-mocks-inbox.
            FleetEvent::InboxItemAnswered { session } => {
                self.push_event(
                    session,
                    SessionEvent::user_input(
                        "(answered by the fleet scenario)".to_string(),
                        "text",
                        None,
                        None,
                        now_ms,
                    ),
                )?;
                self.update_status(session, SessionStatus::Running, now_ms).await
            }
        }
    }

    async fn playback_loop(&self, session_id: String, scenario: Scenario) -> Result<()> {
        let iterator = PlaybackIterator::new(
            &scenario,
            PlaybackOptions {
                speed_multiplier: self.inner.speed_multiplier,
            },
        )?;
        let mut previous = 0_u64;
        for scheduled in iterator {
            let delay = scheduled.at_ms.saturating_sub(previous);
            previous = scheduled.at_ms;
            if delay > 0 {
                sleep(Duration::from_millis(delay)).await;
            }
            self.apply_playback_event(&session_id, scheduled.kind, scheduled.at_ms).await?;
        }

        if let Some(linger) = self.inner.linger_after_timeline_secs {
            sleep(Duration::from_secs_f64(linger)).await;
        }

        Ok(())
    }

    /// Update session status using DashMap's fine-grained locking.
    async fn update_status(
        &self,
        session_id: &str,
        status: SessionStatus,
        timestamp_ms: u64,
    ) -> Result<()> {
        // Take a snapshot under the shard guard and drop it before awaiting:
        // the durable write below must not hold a `DashMap` guard across an
        // await point, and `push_event` needs the same shard afterwards.
        let mut previous = None;
        let updated = match self.inner.sessions.get_mut(session_id) {
            Some(mut entry) => {
                previous = Some(entry.session.internal.session.status.clone());
                entry.session.internal.session.status = status.clone();
                if status == SessionStatus::Running
                    && entry.session.internal.session.started_at.is_none()
                {
                    entry.session.internal.session.started_at = Some(Utc::now());
                }
                if matches!(status, SessionStatus::Completed | SessionStatus::Failed) {
                    entry.session.internal.session.ended_at = Some(Utc::now());
                }
                Some(entry.session.internal.session.clone())
            }
            None => None,
        };

        // Timeline playback is this store's status producer, so it writes
        // through for the same reason `update_session` does: `sessions.status`
        // is the durable inbox's live-vs-dormant routing input. Without it every
        // scenario session would look `queued` to the inbox no matter how far
        // its timeline had advanced.
        if let Some(session) = updated {
            self.inner.durable.persist_status(session_id, &session).await;
            self.inner.lifecycle.session_updated(&session, previous.as_ref(), Some(None));
        }

        self.push_event(session_id, SessionEvent::status(status, timestamp_ms))
    }

    /// Apply a playback event to a session.
    ///
    /// Event/log application uses synchronous DashMap operations for lock-free
    /// access; only the status arms await, because a status transition is also
    /// written through to the durable `sessions` row (see [`Self::update_status`]).
    async fn apply_playback_event(
        &self,
        session_id: &str,
        kind: PlaybackEventKind,
        timestamp_ms: u64,
    ) -> Result<()> {
        match kind {
            PlaybackEventKind::Status { value } => {
                let status = match value.to_lowercase().as_str() {
                    "queued" => SessionStatus::Queued,
                    "provisioning" => SessionStatus::Provisioning,
                    "running" => SessionStatus::Running,
                    "pausing" => SessionStatus::Pausing,
                    "paused" => SessionStatus::Paused,
                    "resuming" => SessionStatus::Resuming,
                    "stopping" => SessionStatus::Stopping,
                    "stopped" => SessionStatus::Stopped,
                    "interrupted" => SessionStatus::Interrupted,
                    "completed" => SessionStatus::Completed,
                    "failed" => SessionStatus::Failed,
                    _ => SessionStatus::Running,
                };
                self.update_status(session_id, status, timestamp_ms).await?;
            }
            PlaybackEventKind::Thinking { text } => {
                self.push_event(
                    session_id,
                    SessionEvent::thought(text.clone(), None, timestamp_ms),
                )?;
                // Also emit a log so early SSE consumers observe activity promptly.
                self.push_event(
                    session_id,
                    SessionEvent::log(
                        SessionLogLevel::Info,
                        format!("thinking: {}", text),
                        None,
                        timestamp_ms,
                    ),
                )?;
            }
            PlaybackEventKind::Assistant { text } => {
                self.push_event(
                    session_id,
                    SessionEvent::log(
                        SessionLogLevel::Info,
                        format!("assistant: {}", text),
                        None,
                        timestamp_ms,
                    ),
                )?;
            }
            PlaybackEventKind::Log { message } => {
                self.push_event(
                    session_id,
                    SessionEvent::log(SessionLogLevel::Info, message, None, timestamp_ms),
                )?;
            }
            PlaybackEventKind::ToolStart { tool_name, args } => {
                let execution_id = self.begin_tool(session_id, &tool_name)?;
                self.push_event(
                    session_id,
                    SessionEvent::tool_use(
                        tool_name,
                        serde_json::to_string(&args).unwrap_or_else(|_| "{}".into()),
                        execution_id,
                        SessionToolStatus::Started,
                        timestamp_ms,
                    ),
                )?;
            }
            PlaybackEventKind::ToolProgress {
                tool_name: _,
                message,
            } => {
                self.push_event(
                    session_id,
                    SessionEvent::log(
                        SessionLogLevel::Info,
                        message,
                        self.current_tool_id(session_id),
                        timestamp_ms,
                    ),
                )?;
            }
            PlaybackEventKind::ToolResult {
                tool_name,
                status,
                output,
            } => {
                let execution_id = self
                    .current_tool_id(session_id)
                    .unwrap_or_else(|| format!("tool_exec_{}", Uuid::new_v4().simple()));
                let tool_status = if status.eq_ignore_ascii_case("error") {
                    SessionToolStatus::Failed
                } else {
                    SessionToolStatus::Completed
                };
                let output_string = output.map(|v| format!("{:?}", v)).unwrap_or_default();
                self.push_event(
                    session_id,
                    SessionEvent::tool_result(
                        tool_name,
                        output_string,
                        execution_id,
                        tool_status,
                        timestamp_ms,
                    ),
                )?;
                self.end_tool(session_id);
            }
            PlaybackEventKind::FileEdit(data) => {
                // Convert AgentEditsData to list of file edit specs
                let specs: Vec<FileEditSpec> = match &data {
                    AgentEditsData::Extended(ext) => ext.files.clone(),
                    AgentEditsData::Simple(simple) => vec![FileEditSpec {
                        path: simple.path.clone(),
                        content: None,
                        mode: None,
                        lines_added: simple.lines_added,
                        lines_removed: simple.lines_removed,
                    }],
                };

                // Emit file edit events for each file
                for spec in specs {
                    self.push_event(
                        session_id,
                        SessionEvent::file_edit(
                            spec.path.clone(),
                            spec.lines_added as usize,
                            spec.lines_removed as usize,
                            None,
                            timestamp_ms,
                        ),
                    )?;
                }
            }
            PlaybackEventKind::UserInput { target, value } => {
                // Emit proper user input event
                let input_type = target.as_deref().unwrap_or("text");
                self.push_event(
                    session_id,
                    SessionEvent::user_input(
                        value,
                        input_type,
                        None, // user_id
                        None, // user_name
                        timestamp_ms,
                    ),
                )?;
            }
            PlaybackEventKind::UserCommand { cmd, cwd } => {
                self.push_event(
                    session_id,
                    SessionEvent::log(
                        SessionLogLevel::Info,
                        format!(
                            "user command{}: {}",
                            cwd.map(|c| format!(" [cwd: {}]", c)).unwrap_or_else(|| "".into()),
                            cmd
                        ),
                        None,
                        timestamp_ms,
                    ),
                )?;
            }
            PlaybackEventKind::Screenshot { label } => {
                self.push_event(
                    session_id,
                    SessionEvent::log(
                        SessionLogLevel::Info,
                        format!("screenshot captured: {}", label),
                        None,
                        timestamp_ms,
                    ),
                )?;
            }
            PlaybackEventKind::Assert(assertion) => {
                self.push_event(
                    session_id,
                    SessionEvent::log(
                        SessionLogLevel::Info,
                        format!("assertion executed: {:?}", assertion),
                        None,
                        timestamp_ms,
                    ),
                )?;
            }
            PlaybackEventKind::Merge => {
                self.push_event(
                    session_id,
                    SessionEvent::log(
                        SessionLogLevel::Info,
                        "scenario marked for merge".into(),
                        None,
                        timestamp_ms,
                    ),
                )?;
            }
            PlaybackEventKind::Complete => {
                self.update_status(session_id, SessionStatus::Completed, timestamp_ms).await?;
            }
            PlaybackEventKind::Error(error) => {
                self.push_event(
                    session_id,
                    SessionEvent::error(
                        format!("scenario error: {} ({})", error.message, error.error_type),
                        timestamp_ms,
                    ),
                )?;
                self.update_status(session_id, SessionStatus::Failed, timestamp_ms).await?;
            }
            PlaybackEventKind::PlanUpdate(plan) => {
                // Convert scenario PlanEntry to API SessionPlanEntry
                let entries: Vec<types::SessionPlanEntry> = plan
                    .entries
                    .iter()
                    .map(|e| types::SessionPlanEntry {
                        content: e.content.as_bytes().to_vec(),
                        priority: e.priority.as_bytes().to_vec(),
                        status: e.status.as_bytes().to_vec(),
                    })
                    .collect();
                let is_update = plan.plan_update.unwrap_or(false);
                self.push_event(
                    session_id,
                    SessionEvent::plan(entries, is_update, timestamp_ms),
                )?;
            }
            PlaybackEventKind::ModeChange(mode) => {
                self.push_event(
                    session_id,
                    SessionEvent::log(
                        SessionLogLevel::Info,
                        format!("mode change: {:?}", mode),
                        None,
                        timestamp_ms,
                    ),
                )?;
            }
            PlaybackEventKind::ModelChange(model) => {
                self.push_event(
                    session_id,
                    SessionEvent::log(
                        SessionLogLevel::Info,
                        format!("model change: {:?}", model),
                        None,
                        timestamp_ms,
                    ),
                )?;
            }
            PlaybackEventKind::EnterMode {
                data,
                is_plan_sugar,
                meta: _,
            } => {
                // Native mode-transition (Agent-Capability-Model CM0). The mock
                // playback backend has no native TUI to drive; record it for
                // visibility. The native-TUI recorder path resolves + executes the
                // agent-restricted native entry via EnterModeData::dispatch.
                self.push_event(
                    session_id,
                    SessionEvent::log(
                        SessionLogLevel::Info,
                        format!(
                            "enter mode: {:?} (plan_sugar={})",
                            data.mode_id, is_plan_sugar
                        ),
                        None,
                        timestamp_ms,
                    ),
                )?;
            }
            PlaybackEventKind::Cancel => {
                self.push_event(
                    session_id,
                    SessionEvent::log(
                        SessionLogLevel::Info,
                        "session cancelled".into(),
                        None,
                        timestamp_ms,
                    ),
                )?;
            }
            PlaybackEventKind::AgentFileReads {
                data: reads,
                meta: _,
            } => {
                // Emit file_read events for each file in the read list
                for read in &reads.files {
                    self.push_event(
                        session_id,
                        SessionEvent::file_read(read.path.clone(), timestamp_ms),
                    )?;
                }
            }
            PlaybackEventKind::AgentPermissionRequest { data: req, meta } => {
                let meta_str = meta
                    .as_ref()
                    .and_then(|m| serde_yaml::to_string(m).ok())
                    .map(|s| s.replace('\n', " "));
                self.push_event(
                    session_id,
                    SessionEvent::log(
                        SessionLogLevel::Info,
                        format!(
                            "agent permission request: {:?}{}",
                            req,
                            meta_str.map(|m| format!(" meta={}", m.trim())).unwrap_or_default()
                        ),
                        None,
                        timestamp_ms,
                    ),
                )?;
            }
            PlaybackEventKind::AgentQuestion { data, meta } => {
                // Translate the agent-agnostic question to the reference agent's
                // concrete mechanism (Claude `AskUserQuestion`) so the RestTask
                // harness surfaces the structured question rather than dropping it
                // (Agent-Question-Automation M1). No real agent is launched.
                use ah_scenario_format::agent_question::{QuestionAgent, build_tool_call};
                let call = build_tool_call(QuestionAgent::Claude, &data);
                let meta_str = meta
                    .as_ref()
                    .and_then(|m| serde_yaml::to_string(m).ok())
                    .map(|s| s.replace('\n', " "));
                self.push_event(
                    session_id,
                    SessionEvent::log(
                        SessionLogLevel::Info,
                        format!(
                            "agent question ({}): tool={}{}",
                            call.agent.label(),
                            call.tool_name,
                            meta_str.map(|m| format!(" meta={}", m.trim())).unwrap_or_default()
                        ),
                        None,
                        timestamp_ms,
                    ),
                )?;
            }
            PlaybackEventKind::ChannelInbound { data } => {
                self.push_event(
                    session_id,
                    SessionEvent::log(
                        SessionLogLevel::Info,
                        format!("channel inbound: {:?}", data),
                        None,
                        timestamp_ms,
                    ),
                )?;
            }
            PlaybackEventKind::PresenceChange { data } => {
                self.push_event(
                    session_id,
                    SessionEvent::log(
                        SessionLogLevel::Info,
                        format!("presence change: {:?}", data),
                        None,
                        timestamp_ms,
                    ),
                )?;
            }
        }
        Ok(())
    }

    /// Push an event to a session using single DashMap access.
    /// Session and broadcaster are co-located for lock-free operation.
    fn push_event(&self, session_id: &str, event: SessionEvent) -> Result<()> {
        if let Some(mut entry) = self.inner.sessions.get_mut(session_id) {
            // Update session state
            entry.session.events.push(event.clone());
            if let SessionEvent::Status(status) = &event {
                entry.session.internal.session.status = status.status.clone();
                if status.status == SessionStatus::Running
                    && entry.session.internal.session.started_at.is_none()
                {
                    entry.session.internal.session.started_at = Some(Utc::now());
                }
                if matches!(
                    status.status,
                    SessionStatus::Completed | SessionStatus::Failed
                ) {
                    entry.session.internal.session.ended_at = Some(Utc::now());
                }
            }
            // Broadcast the event (co-located broadcaster)
            let _ = entry.broadcaster.send(event.clone());
        } else {
            return Ok(());
        }
        // Report it as a server's store does, once the session's entry is
        // released.
        let observers = self
            .inner
            .observers
            .lock()
            .map(|observers| observers.clone())
            .unwrap_or_default();
        for observer in observers {
            observer.observe(session_id, &event);
        }
        Ok(())
    }

    /// Begin a tool execution using synchronous DashMap access.
    fn begin_tool(&self, session_id: &str, tool_name: &str) -> Result<String> {
        if let Some(mut entry) = self.inner.sessions.get_mut(session_id) {
            entry.session.tool_counter += 1;
            let execution_id = format!("tool-{}", entry.session.tool_counter);
            entry.session.active_tool = Some(ActiveTool {
                execution_id: execution_id.clone(),
            });
            // Broadcast the tool start event
            let _ = entry.broadcaster.send(SessionEvent::tool_use(
                tool_name.to_string(),
                "".to_string(),
                execution_id.clone(),
                SessionToolStatus::Started,
                current_timestamp(),
            ));
            return Ok(execution_id);
        }
        Err(anyhow::anyhow!("session not found"))
    }

    /// Get current tool ID using synchronous DashMap access.
    fn current_tool_id(&self, session_id: &str) -> Option<String> {
        self.inner
            .sessions
            .get(session_id)
            .and_then(|entry| entry.session.active_tool.as_ref().map(|t| t.execution_id.clone()))
    }

    /// End a tool execution using synchronous DashMap access.
    fn end_tool(&self, session_id: &str) {
        if let Some(mut entry) = self.inner.sessions.get_mut(session_id) {
            entry.session.active_tool = None;
        }
    }
}

fn current_timestamp() -> u64 {
    Utc::now().timestamp_millis() as u64
}

/// Session store that spawns real ACP agents via AcpBridge.
///
/// This store wraps InMemorySessionStore and spawns actual agent processes
/// when sessions are created with `acp_stdio_launch_command`. This is used
/// for E2E testing where we want to exercise the real ACP communication path
/// (RestTaskHarness M3) rather than scenario playback.
///
/// # Architecture
///
/// When `create_session` is called with an agent that has `acp_stdio_launch_command`:
/// 1. Session is created in the underlying InMemorySessionStore
/// 2. AcpBridge spawns the agent process (e.g., mock-agent)
/// 3. Agent sends ACP messages → AcpBridge handles them → events flow to session store
/// 4. SSE subscribers receive events as they're generated
///
/// # Usage
///
/// ```rust,ignore
/// let store = AcpBridgeSessionStore::new(working_dir, DeploymentMode::SingleUser, db);
/// let deps = RealAgentDependencies::new(config, store).await?;
/// let server = Server::with_state(config, deps.into_state()).await?;
/// ```
#[derive(Clone)]
pub struct AcpBridgeSessionStore {
    inner: Arc<AcpBridgeSessionStoreInner>,
}

struct AcpBridgeSessionStoreInner {
    /// Underlying session store for persistence (wrapped in Arc for sharing with bridge)
    store: Arc<dyn SessionStore>,

    /// ACP bridge for spawning and managing agents
    bridge: AcpBridge,

    /// Working directory for agent sessions (where files are created)
    working_dir: PathBuf,
}

impl AcpBridgeSessionStore {
    /// Create a new AcpBridgeSessionStore with explicit namespace semantics.
    ///
    /// The working directory is where agent sessions will operate - file reads/writes
    /// will be scoped to this directory for security. The deployment mode is
    /// forwarded to the underlying mock store so MultiTenant callers cannot
    /// accidentally enable SingleUser fixture namespaces. `db` must be the same
    /// database the surrounding `AppState` uses, because the inner mock store
    /// reconciles session status against its `sessions` rows and exposes its
    /// durable session-delivery inbox.
    pub fn new(working_dir: PathBuf, deployment_mode: DeploymentMode, db: Arc<Database>) -> Self {
        // Create a mock control state for this store
        let mock_control_state = MockControlState::new();
        // Create the store in an Arc so we can share it with the bridge
        let store: Arc<dyn SessionStore> = Arc::new(MockControlSessionStore::new(
            mock_control_state,
            deployment_mode,
            db,
        ));
        // The bridge needs a reference to the session store to emit events
        let bridge = AcpBridge::new(Arc::clone(&store));

        Self {
            inner: Arc::new(AcpBridgeSessionStoreInner {
                store,
                bridge,
                working_dir,
            }),
        }
    }

    /// Get a reference to the underlying AcpBridge.
    ///
    /// This allows external code to interact with spawned agents directly.
    pub fn bridge(&self) -> &AcpBridge {
        &self.inner.bridge
    }

    /// Spawn an agent for the given session.
    ///
    /// This is called internally when a session is created with `acp_stdio_launch_command`,
    /// but can also be called externally if needed for testing.
    ///
    /// # Arguments
    /// * `session_id` - The session ID for this agent
    /// * `launch_command` - The ACP command to spawn
    /// * `prompt` - The initial prompt for the agent
    /// * `workspace_config` - Optional workspace provisioning config. If provided,
    ///   the workspace will be provisioned (e.g., git worktree created) before spawning.
    ///
    /// # Returns
    /// The actual workspace path where the agent is running.
    pub async fn spawn_agent_for_session(
        &self,
        session_id: &str,
        launch_command: &ah_domain_types::AcpLaunchCommand,
        prompt: &str,
        workspace_config: Option<&WorkspaceProvisionConfig>,
    ) -> Result<PathBuf> {
        // Determine the working directory - provision workspace if config provided
        let working_dir = if let Some(config) = workspace_config {
            // Provision the workspace based on working_copy_mode
            match provision_workspace(&config.source_path, &config.working_copy_mode).await {
                Ok(Some(provisioned)) => {
                    tracing::info!(
                        session_id = %session_id,
                        exec_path = %provisioned.exec_path.display(),
                        "Using provisioned workspace for agent"
                    );
                    provisioned.exec_path
                }
                Ok(None) => {
                    // In-place mode or already isolated - use source path
                    tracing::debug!(
                        session_id = %session_id,
                        "Using source path directly (in_place mode)"
                    );
                    config.source_path.clone()
                }
                Err(e) => {
                    tracing::error!(
                        session_id = %session_id,
                        error = %e,
                        "Failed to provision workspace, falling back to default"
                    );
                    self.inner.working_dir.clone()
                }
            }
        } else {
            // No workspace config - use the default working dir
            self.inner.working_dir.clone()
        };

        // The session's workspace is set before the agent starts, so the
        // store records its Git launch baseline (`session_git::record_session`)
        // from the workspace as provisioned. Set after the spawn, the baseline
        // could be taken once the agent had already edited the worktree (or,
        // by an earlier status update, from the source repository), and the
        // agent's changes were missing from the session's files and diff.
        if let Ok(Some(mut session)) = self.inner.store.get_session(session_id).await {
            session.session.workspace.mount_path = working_dir.to_string_lossy().to_string();
            if let Err(error) = self.inner.store.update_session(session_id, &session).await {
                tracing::warn!(session_id = %session_id, "could not record the session's workspace before its agent starts: {error:#}");
            }
        }

        let config = AcpAgentSpawnConfig {
            launch_command: launch_command.clone(),
            working_dir: working_dir.clone(),
            session_id: session_id.to_string(),
            prompt: prompt.to_string(),
            protocol_version: 1,
            // The mock ACP bridge admits no session obligation.
            supervision: None,
        };

        self.inner.bridge.spawn_agent(config).await?;
        Ok(working_dir)
    }
}

#[async_trait::async_trait]
impl ah_local_db::session_git_state::Store for AcpBridgeSessionStore {
    async fn inspection_load(&self, id: &str) -> anyhow::Result<Option<String>> {
        self.inner.store.inspection_load(id).await
    }
    async fn inspection_cas(
        &self,
        id: &str,
        expected: Option<&str>,
        value: &str,
    ) -> anyhow::Result<bool> {
        self.inner.store.inspection_cas(id, expected, value).await
    }
}

impl AcpBridgeSessionStore {
    /// Create sessions in the underlying store — bound to `task_id` from
    /// their first durable row when given
    /// ([`SessionStore::create_task_sessions`]) — and spawn their ACP agents.
    async fn create_and_spawn(
        &self,
        request: &CreateTaskRequest,
        team: Option<&ah_local_db::TeamId>,
        task_id: Option<&str>,
    ) -> anyhow::Result<Vec<String>> {
        // Create sessions in the underlying store
        let session_ids = match task_id {
            Some(task_id) => self.inner.store.create_task_sessions(request, team, task_id).await?,
            None => self.inner.store.create_session_for_team(request, team).await?,
        };

        // Extract workspace provisioning config from request if available
        let workspace_config = if let (Some(mode), Some(path)) =
            (&request.working_copy_mode, &request.workspace_path)
        {
            Some(WorkspaceProvisionConfig {
                working_copy_mode: mode.clone(),
                source_path: PathBuf::from(path),
            })
        } else {
            None
        };

        // Spawn agents for sessions that have acp_stdio_launch_command
        for (agent_idx, agent_config) in request.agents.iter().enumerate() {
            if let Some(ref launch_cmd) = agent_config.acp_stdio_launch_command {
                // Calculate which session IDs belong to this agent config
                let start_idx: usize = request.agents.iter().take(agent_idx).map(|a| a.count).sum();

                for instance_idx in 0..agent_config.count {
                    let session_idx = start_idx + instance_idx;
                    if session_idx < session_ids.len() {
                        let session_id = &session_ids[session_idx];

                        tracing::info!(
                            session_id = %session_id,
                            command = %launch_cmd.to_command_string(),
                            working_copy_mode = ?request.working_copy_mode,
                            "Spawning ACP agent for session"
                        );

                        // Emit workspace provisioning event if workspace config is present
                        // and mode is not in_place (which doesn't require async provisioning)
                        let needs_provisioning = workspace_config
                            .as_ref()
                            .is_some_and(|cfg| cfg.working_copy_mode != "in_place");
                        if needs_provisioning {
                            let mode = workspace_config
                                .as_ref()
                                .map(|c| c.working_copy_mode.as_str())
                                .unwrap_or("unknown");
                            let _ = self
                                .inner
                                .store
                                .add_session_event(
                                    session_id,
                                    SessionEvent::workspace_provisioning(
                                        mode,
                                        None,
                                        current_timestamp(),
                                    ),
                                )
                                .await;
                        }

                        // Spawn the agent with workspace provisioning if configured
                        match self
                            .spawn_agent_for_session(
                                session_id,
                                launch_cmd,
                                &request.prompt,
                                workspace_config.as_ref(),
                            )
                            .await
                        {
                            Ok(workspace_path) => {
                                // Update session's workspace info with the provisioned path
                                if let Ok(Some(mut session)) =
                                    self.inner.store.get_session(session_id).await
                                {
                                    session.session.workspace.mount_path =
                                        workspace_path.to_string_lossy().to_string();
                                    let _ =
                                        self.inner.store.update_session(session_id, &session).await;
                                    tracing::debug!(
                                        session_id = %session_id,
                                        mount_path = %workspace_path.display(),
                                        "Updated session workspace path"
                                    );
                                }

                                // Emit workspace ready event
                                let mode = workspace_config
                                    .as_ref()
                                    .map(|c| c.working_copy_mode.as_str())
                                    .unwrap_or("in_place");
                                let provider = match mode {
                                    "overlay" => "agentharborfs",
                                    "snapshot" => "zfs", // or btrfs, but we don't know here
                                    "git_worktree" => "git",
                                    _ => "none",
                                };
                                let _ = self
                                    .inner
                                    .store
                                    .add_session_event(
                                        session_id,
                                        SessionEvent::workspace_ready(
                                            &workspace_path.to_string_lossy(),
                                            mode,
                                            provider,
                                            current_timestamp(),
                                        ),
                                    )
                                    .await;
                            }
                            Err(e) => {
                                tracing::error!(
                                    session_id = %session_id,
                                    error = %e,
                                    "Failed to spawn ACP agent for session"
                                );

                                // Emit workspace error event if workspace provisioning was attempted
                                if needs_provisioning {
                                    let mode = workspace_config
                                        .as_ref()
                                        .map(|c| c.working_copy_mode.as_str())
                                        .unwrap_or("unknown");
                                    let _ = self
                                        .inner
                                        .store
                                        .add_session_event(
                                            session_id,
                                            SessionEvent::workspace_error(
                                                mode,
                                                None,
                                                &e.to_string(),
                                                current_timestamp(),
                                            ),
                                        )
                                        .await;
                                }

                                // Update session status to failed
                                let _ = self
                                    .inner
                                    .store
                                    .add_session_event(
                                        session_id,
                                        SessionEvent::status(
                                            SessionStatus::Failed,
                                            current_timestamp(),
                                        ),
                                    )
                                    .await;
                            }
                        }
                    }
                }
            }
        }

        Ok(session_ids)
    }
}

#[async_trait]
impl SessionStore for AcpBridgeSessionStore {
    async fn publish_recorder_terminal_status(
        &self,
        id: &str,
        status: ah_rest_api_contract::SessionStatus,
    ) -> anyhow::Result<()> {
        self.inner.store.publish_recorder_terminal_status(id, status).await
    }

    async fn create_session(&self, request: &CreateTaskRequest) -> anyhow::Result<Vec<String>> {
        self.create_session_for_team(request, None).await
    }

    async fn create_session_for_team(
        &self,
        request: &CreateTaskRequest,
        team: Option<&ah_local_db::TeamId>,
    ) -> anyhow::Result<Vec<String>> {
        self.create_and_spawn(request, team, None).await
    }

    async fn create_task_sessions(
        &self,
        request: &CreateTaskRequest,
        team: Option<&ah_local_db::TeamId>,
        task_id: &str,
    ) -> anyhow::Result<Vec<String>> {
        self.create_and_spawn(request, team, Some(task_id)).await
    }

    // The underlying store creates the sessions, so it holds their one-off
    // credentials: it answers whether one can be held, and forgets it.
    async fn check_one_off_key_can_be_held(
        &self,
        request: &CreateTaskRequest,
    ) -> Result<(), crate::session_credentials::VaultLocked> {
        self.inner.store.check_one_off_key_can_be_held(request).await
    }

    async fn forget_session_llm_credential(&self, session_id: &str) {
        self.inner.store.forget_session_llm_credential(session_id).await
    }

    async fn get_session(&self, session_id: &str) -> anyhow::Result<Option<InternalSession>> {
        self.inner.store.get_session(session_id).await
    }

    async fn get_session_for_tenant(
        &self,
        session_id: &str,
        org_id: &str,
        allow_unscoped: bool,
    ) -> anyhow::Result<Option<InternalSession>> {
        // Preserve the underlying store's deployment-mode guard. Relying on
        // the trait default here would apply the caller's `allow_unscoped`
        // value directly and bypass MockControlSessionStore's fail-closed
        // MultiTenant behavior.
        self.inner
            .store
            .get_session_for_tenant(session_id, org_id, allow_unscoped)
            .await
    }

    async fn update_session(
        &self,
        session_id: &str,
        session: &InternalSession,
    ) -> anyhow::Result<()> {
        self.inner.store.update_session(session_id, session).await
    }

    async fn cache_persisted_session(
        &self,
        session: InternalSession,
        task_id: Option<String>,
    ) -> anyhow::Result<()> {
        self.inner.store.cache_persisted_session(session, task_id).await
    }

    async fn cache_persisted_session_for_team(
        &self,
        session: InternalSession,
        task_id: Option<String>,
        team: Option<&ah_local_db::TeamId>,
    ) -> anyhow::Result<()> {
        self.inner.store.cache_persisted_session_for_team(session, task_id, team).await
    }

    async fn session_team_scope_for_tenant(
        &self,
        session_id: &str,
        org_id: &str,
        allow_unscoped: bool,
    ) -> anyhow::Result<Option<Option<String>>> {
        self.inner
            .store
            .session_team_scope_for_tenant(session_id, org_id, allow_unscoped)
            .await
    }

    async fn delete_session(&self, session_id: &str) -> anyhow::Result<()> {
        // Stop the agent if running
        let _ = self.inner.bridge.stop_agent(session_id).await;
        self.inner.store.delete_session(session_id).await
    }

    async fn list_sessions(&self, filters: &FilterQuery) -> anyhow::Result<Vec<Session>> {
        self.inner.store.list_sessions(filters).await
    }

    async fn list_sessions_for_tenant(
        &self,
        filters: &FilterQuery,
        org_id: &str,
        allow_unscoped: bool,
    ) -> anyhow::Result<Vec<Session>> {
        // The trait default clears `filters.org_id` before calling
        // `list_sessions`. That both bypasses the inner mode-specific policy
        // and forces this bucketed store back to tenant zero. Delegate the
        // complete tenant-aware operation instead.
        self.inner.store.list_sessions_for_tenant(filters, org_id, allow_unscoped).await
    }

    async fn associate_session_with_task(
        &self,
        session_id: &str,
        task_id: &str,
    ) -> anyhow::Result<()> {
        self.inner.store.associate_session_with_task(session_id, task_id).await
    }

    async fn add_session_event(&self, session_id: &str, event: SessionEvent) -> anyhow::Result<()> {
        self.inner.store.add_session_event(session_id, event).await
    }

    async fn add_session_log(&self, session_id: &str, log: LogEntry) -> anyhow::Result<()> {
        self.inner.store.add_session_log(session_id, log).await
    }

    async fn get_session_logs(
        &self,
        session_id: &str,
        query: &LogQuery,
    ) -> anyhow::Result<Vec<LogEntry>> {
        self.inner.store.get_session_logs(session_id, query).await
    }

    async fn get_session_events(&self, session_id: &str) -> anyhow::Result<Vec<SessionEvent>> {
        self.inner.store.get_session_events(session_id).await
    }

    async fn subscribe_session_events(
        &self,
        session_id: &str,
    ) -> Option<broadcast::Receiver<SessionEvent>> {
        self.inner.store.subscribe_session_events(session_id).await
    }
}

/// Dependency wiring for the REST server with real ACP agent spawning.
///
/// This is the counterpart to MockServerDependencies for E2E testing scenarios
/// where we want to spawn actual agents (like mock-agent) and exercise the
/// full ACP communication pipeline.
///
/// # Key Differences from MockServerDependencies
///
/// - Uses `AcpBridgeSessionStore` instead of `ScenarioSessionStore`
/// - Spawns real agent processes via `AcpBridge`
/// - Agents communicate via ACP over stdio
/// - Events flow from agent → AcpBridge → SessionStore → SSE subscribers
///
/// # Example
///
/// ```rust,ignore
/// let deps = RealAgentDependencies::new(config, working_dir).await?;
/// let server = Server::with_state(config, deps.into_state()).await?;
/// ```
pub struct RealAgentDependencies {
    state: AppState,
    /// Exposed for tests that need to access the session store directly
    session_store: AcpBridgeSessionStore,
}

impl RealAgentDependencies {
    /// Create new dependencies that spawn real ACP agents.
    ///
    /// # Arguments
    ///
    /// * `config` - Server configuration
    /// * `working_dir` - Working directory for agent sessions
    pub async fn new(config: ServerConfig, working_dir: PathBuf) -> Result<Self> {
        let db = Arc::new(Database::open_in_memory().await?);
        // The capability registry: the step capabilities and the connector
        // capabilities, with the tiers the served connectors give them
        // (Department-SaaS-Connectors.md § "The connector entries of the
        // registry"). A failure stops the server rather than leaving it with
        // the step capabilities alone.
        let capability_registry =
            crate::handlers::connector_catalog::load_capability_registry().await?;
        let session_store =
            AcpBridgeSessionStore::new(working_dir, config.deployment_mode, Arc::clone(&db));

        let token_cipher = Arc::new(ah_bot_manager::TokenCipher::generate());
        let data_key_manager = Arc::new(ah_bot_manager::TenantDataKeyManager::new(
            Arc::clone(&db),
            Arc::clone(&token_cipher),
        ));
        let channel_store: Arc<dyn ah_bot_manager::ChannelStore> = Arc::new(
            ah_bot_manager::DbChannelStore::new(Arc::clone(&db), Arc::clone(&data_key_manager)),
        );
        let background_channel_store = Arc::clone(&channel_store);
        let channel_router =
            crate::dependencies::build_initial_channel_router_from_store(channel_store.as_ref())
                .await;
        let db_for_m2 = Arc::clone(&db);
        // Org-Context M3: the mock/E2E AppState installs the production
        // header-free `DefaultGranteeResolver` (principal + workspace org.toml).
        // A test that needs a specific caller role / grantee authority injects a
        // `StubGranteeResolver` via `MockServerDependencies::with_grantee_resolver`.
        let grantee_resolver: Arc<dyn crate::grantee_resolver::GranteeResolver> = Arc::new(
            crate::grantee_resolver::DefaultGranteeResolver::new(Arc::clone(&db)),
        );
        let state = AppState {
            db,
            background_db: Arc::clone(&db_for_m2),
            badge_service_pool: None,
            voice_rings: crate::voice_engine::VoiceCalls::new(&config.voice_call),
            voice_endpoints: std::sync::Arc::new(crate::voice_endpoints::VoiceEndpoints::default()),
            config,
            chat_history_keys: crate::state::unconfigured_chat_history_keys(),
            session_index: Default::default(),
            marketplace_catalog: Arc::new(crate::state::MarketplaceCatalogState::new()),
            canvas_replay: Arc::new(crate::handlers::canvas_replay::CanvasReplayStore::new()),
            credentials: Some(Arc::new(
                crate::credentials_provider::InMemoryCredentialsProvider::new(),
            )),
            session_store: Arc::new(session_store.clone()) as Arc<dyn SessionStore>,
            background_session_store: Arc::new(session_store.clone()) as Arc<dyn SessionStore>,
            agentharborfs_snapshots: Arc::new(
                crate::agentharborfs_snapshots::AgentHarborFsSnapshotService::new(),
            ),
            task_controller: Some(Arc::new(MockTaskController::default())),
            agent_catalog: Arc::new(ah_core::agent_catalog::RemoteAgentCatalog::default_catalog()),
            mock_control_state: None,
            starting_point_provider: None,
            starting_point_ownership: std::sync::Arc::new(
                crate::state::StartingPointOwnershipRegistry::new(),
            ),
            branch_maintenance_service: None,
            branch_maintenance_tracked_refs: std::sync::Arc::new(Vec::new()),
            branch_maintenance_shutdown_tx: std::sync::Arc::new(std::sync::Mutex::new(None)),
            host_registry: Arc::new(
                crate::fleet_assignment::DynamicHostRegistry::with_standard_hosts(),
            ),
            enrollment_service: Some(crate::enrollment::EnrollmentService::new_for_tests(
                Arc::clone(&db_for_m2),
            )),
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
            direct_sessions: Arc::default(),
            handoff_hosts: Arc::default(),
            onboarding: None,
            daemon_channels: Default::default(),
            session_presence: Default::default(),
            sdk_tokens: Arc::new(crate::sdk_auth::SdkTokenIssuer::new_ephemeral()),
            session_listener: Default::default(),
            session_exporters: Arc::default(),
            ui_auth: Default::default(),
            data_access: Default::default(),
            person_credentials: Default::default(),
            approval_front_end_challenges: Default::default(),
            approval_surface_hosts: Default::default(),
            editor_windows: Arc::new(crate::state::EditorWindowRegistry::new()),
            workspace_events: Default::default(),
            side_effects: Default::default(),
            cache_warmth: Default::default(),
            proxy_usage: Default::default(),
            plan_worth: Default::default(),
            watch_limits: Default::default(),
            context_asks: Default::default(),
            account_switches: Default::default(),
            reconnect_window: Default::default(),
            checkpoint_liveness: Default::default(),
            upgrade_marks: Default::default(),
            inbox: Default::default(),
            voice_always_on: Arc::new(crate::state::VoiceAlwaysOnStore::new()),
            voice_calls: Arc::new(crate::state::VoiceCallStore::new()),
            manager_thinking_assistants: Arc::new(
                crate::state::ManagerThinkingAssistantStore::new(),
            ),
            hosted_platform: Arc::new(crate::state::HostedPlatformStore::new()),
            channel_router,
            channel_store,
            background_channel_store,
            data_key_manager,
            platform_telegram_client: None,
            chat_bindings: Arc::new(ah_bot_manager::ChatBindingStore::new(Arc::clone(
                &db_for_m2,
            ))),
            background_chat_bindings: Arc::new(ah_bot_manager::ChatBindingStore::new(Arc::clone(
                &db_for_m2,
            ))),
            chat_room_bindings: Arc::new(ah_bot_manager::ChatRoomBindingStore::new(Arc::clone(
                &db_for_m2,
            ))),
            background_chat_room_bindings: Arc::new(ah_bot_manager::ChatRoomBindingStore::new(
                Arc::clone(&db_for_m2),
            )),
            chat_workspace_access: None,
            chat_workspace_list: None,
            chat_picker_state: crate::channel_inbound::PickerState::new(),
            chat_attention_classifier: None,
            chat_rbac_policy: Some(Arc::new(crate::chat_rbac::ChatRbacPolicy::new(
                ah_bot_manager::ChatRbacStore::new(Arc::clone(&db_for_m2)),
            ))),
            chat_rbac_store: Arc::new(ah_bot_manager::ChatRbacStore::new(Arc::clone(&db_for_m2))),
            chat_roles_lookup: None,
            start_token_signer: Arc::new(
                ah_bot_manager::StartTokenSigner::generate().expect("generate start-token signer"),
            ),
            start_token_seen: Arc::new(ah_bot_manager::DbJtiSeenSet::new(Arc::clone(&db_for_m2))),
            webhook_inboxes: Arc::new(ah_bot_manager::WebhookInboxRegistry::new()),
            telegram_api_per_row: None,
            channel_change_notifier: Arc::new(ah_bot_manager::LocalBroadcast::new()),
            chat_org_installs: Arc::new(ah_bot_manager::ChatOrgInstallStore::new(Arc::clone(
                &db_for_m2,
            ))),
            slack_dispatcher: None,
            slack_api_per_row: None,
            chat_project_bindings: Arc::new(ah_bot_manager::ChatProjectBindingStore::new(
                Arc::clone(&db_for_m2),
            )),
            chat_webhook_deliveries: Arc::new(ah_bot_manager::ChatWebhookDeliveryStore::new(
                Arc::clone(&db_for_m2),
            )),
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
                    std::sync::Arc::clone(&db_for_m2),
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
            // Notification-Routing A.1: mock deps don't expose the
            // store; tests that exercise the notification-routes
            // surface use `DefaultServerDependencies` against a
            // per-test sqlite file.
            notification_routes: None,
            // Notification-Routing A.2: mock deps run without sinks;
            // tests that exercise inbox publish/list/ack flows should
            // use `DefaultServerDependencies` against a per-test sqlite
            // file (which builds the registry with the WebUiInboxSink).
            notification_sinks: ah_notification_routing::SinkRegistry::new(),
            // Notification-Routing A.3: no resolver in mock deps; mirrors
            // the `None` store above.  Resolver-dependent tests use the
            // default deps path.
            notification_resolver: None,
            notification_webpush: None,
            notification_screens: Default::default(),
            notification_screen_hub: Default::default(),
            notification_awaiters: std::sync::Arc::new(
                ah_notification_routing::PendingAwaitRegistry::new(),
            ),
            // AMPA v1.1 E.2 — empty manifest store for ACP-flavor mock deps.
            ampa_manifest_store: ah_ampa_placement::ManifestStore::new(),
            // Phase F.4: session runtime is `None` in ACP-flavor mock deps.
            delegated_agent_session_runtime: None,
            // Executor-Enrollment M14/M15 — see `dependencies.rs`.
            executor_presence: std::sync::Arc::new(
                crate::executor_presence::ExecutorPresenceRegistry::new(
                    crate::executor_presence::PresenceConfig::tight_for_tests(),
                ),
            ),
            executor_session_router: None,
            // LR1 default: `MockActivator` so ACP-flavored mock deps
            // expose the same observable activation hook as the
            // primary mock-deps path above.
            executor_activator: std::sync::Arc::new(crate::service_activator::MockActivator::new()),
            executor_activation_wait: std::time::Duration::from_millis(500),
            // Phase F.10: outbound transport + audit writer `None`.
            delegated_agent_outbound_transport: None,
            delegated_agent_outbound_audit_writer: None,
            // Phase S.4: scheduled-tasks wakeup channel `None`; ACP-
            // flavor mock deps don't spawn a Runner.
            cost_budget_notifier: None,
            suggestion_notifier: None,
            // Session-Sharing M11: OSS default = no metering / no enforced-SSO.
            share_meter: None,
            grantee_sso_gate: None,
            switch_os: None,
            scheduled_tasks_wakeup_tx: None,
            practice_resources: Default::default(),
            scheduled_tasks_clock: std::sync::Arc::new(
                ah_scheduled_tasks_runtime::SystemClock::new(),
            ),
            scheduled_tasks_shutdown_tx: std::sync::Arc::new(std::sync::Mutex::new(None)),
            // LR3: default launcher; tests inject a stub via post-build
            // AppState mutation.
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
            grantee_resolver,
            capability_registry: std::sync::Arc::new(capability_registry),
        };
        // The inbox follows the store's events, as a server's does, so its
        // feed moves when a scenario parks or releases a session.
        state.inbox.watch_store(&state.session_store);
        // The recording summaries the session list reads, kept as a server
        // keeps them; the backfill task ends with the test's runtime.
        crate::recording_summaries::start(&state);

        Ok(Self {
            state,
            session_store,
        })
    }

    /// Get a reference to the session store.
    ///
    /// This is useful for tests that need to access the AcpBridge directly.
    pub fn session_store(&self) -> &AcpBridgeSessionStore {
        &self.session_store
    }

    /// Consume the dependency builder and return the resulting app state.
    pub fn into_state(self) -> AppState {
        self.state
    }
}
