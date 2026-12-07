// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The remote REST hand-off delivers a task's Extension selection, or refuses
//! the task before anything is sent (Department SaaS Connectors M8, slice B1).
//!
//! Governing text: the platform's `specs/Third-Party-Web-Integration.md`
//! § "Department SaaS connector hosts through the out-of-uid broker", rule 11
//! and decisions 13, 18 and 20; the product's
//! `specs/Department-SaaS-Connectors.md`, M8 item 8 (decisions D2 and D4); and
//! `issues/2026-11-28-remote-hand-offs-and-hosted-placement-drop-a-tasks-extension-selection.org`.
//!
//! Each test runs two real Agent Harbor servers. The originating server's
//! executor launches an image-backed task, which the launch hands to the
//! "full Agent Harbor server inside the launched environment" over REST
//! (`dispatch_remote_rest_task` through the production
//! `RestClientRemoteRestTaskDispatcher`). The target server is the second
//! real server, so what it records is what the hand-off sent:
//!
//! - `a_remote_rest_handoff_delivers_the_tasks_extension_selection`: the
//!   target task records the same selection (`with` with a pinned version and
//!   per-task options, `without`, and a role's selection) as the originating
//!   task, which the target's own launch resolves. It is also the negative
//!   control of the grant test: the same task, without the grant, is handed
//!   off.
//! - `a_remote_rest_handoff_whose_extension_bundle_is_over_one_mib_is_refused_before_anything_is_sent`:
//!   the originating session fails naming the selection and the cap, and the
//!   target holds no session.
//! - `a_session_under_a_third_party_grant_is_refused_a_remote_rest_handoff_before_anything_is_sent`:
//!   under `AH_THIRD_PARTY_GRANT` the originating session fails naming the
//!   grant, and the target holds no session.
//!
//! # Mocks
//!
//! One substitution, justified as in `feedback_channel_symmetry.rs`:
//! `HandoffTargetLauncher` stands in for the provider-native image launcher
//! (a container or VM booted from the image). The launch's whole observable
//! contract to the executor is "a full Agent Harbor server is at this URL",
//! and the second server here is that real server; only the container around
//! it is not. The real launchers have their own live tests
//! (`devcontainer_image_task_launch_live.rs`, `local_vm_image_task_launch_live.rs`).
//! The target server runs no executor (read-only dependencies), so it records
//! the task without launching an agent, which is all these tests read.
//!
//! The grant marker is this process's `AH_THIRD_PARTY_GRANT`, which the
//! executor reads as every other launch-time refusal of a third-party session
//! does. The grant test sets it before any other thread exists (nextest runs
//! each test in its own process).
//!
//! Each test writes its log under `target/test-logs/remote-rest-handoff-extension-selection/`
//! and prints the path only on failure.

use std::{
    collections::{BTreeMap, HashMap},
    fs,
    io::Write as _,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

use ah_domain_types::starting_point::{
    StartingPointArchitecture, StartingPointArtifactKind, StartingPointExecutionEnvironment,
    StartingPointExecutionEnvironmentKind,
};
use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild};
use ah_local_db::{
    RecordLayer4BranchStartingPointArtifactParams, StartingPointStore, TenantContext,
};
use ah_rest_api_contract::{
    CreateTaskRequest, ExtensionsRequest, ExtensionsWithEntry, FilterQuery, OutputConfig,
    RepoConfig, RepoMode, RoleExtensionsRequest, RuntimeConfig, RuntimeType, SessionEvent,
    SessionStatus,
};
use ah_rest_client::{AuthConfig, RestClient};
use ah_rest_server::{
    Server, ServerConfig,
    dependencies::{DefaultServerDependencies, TaskController},
    executor::{RestClientRemoteRestTaskDispatcher, TaskExecutor},
    models::{DatabaseSessionStore, SessionStore, StoredExtensionsRequest},
    starting_point_image_launcher::{
        ProviderNativeImageLaunchOutcome, ProviderNativeImageLaunchRequest,
        ProviderNativeImageLauncher,
    },
    state::AppState,
};
use async_trait::async_trait;
use serde_json::Value;
use tokio::task::JoinHandle;

const HANDOFF_REPO_URL: &str = "https://example.test/handoff-extensions.git";
const HANDOFF_COMMIT: &str = "handoff-extensions-commit";
/// The hand-off's Extension bundle cap, written out independently of the
/// implementation's constant (1 MiB, decision 20).
const ONE_MIB: usize = 1_048_576;

// =============================================================================
// Logging (one file per test; path printed only on failure)
// =============================================================================

struct TestLog {
    path: PathBuf,
    file: fs::File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/test-logs/remote-rest-handoff-extension-selection");
        fs::create_dir_all(&dir).expect("create the test log directory");
        let path = dir.join(format!("{name}-{}.log", std::process::id()));
        let file = fs::File::create(&path).expect("create the test log");
        Self { path, file }
    }

    fn record(&mut self, text: impl AsRef<str>) {
        writeln!(self.file, "{}", text.as_ref()).expect("write the test log");
    }
}

impl Drop for TestLog {
    // Test-failure output pointing at the log (allowed for tests by
    // specs/Logging-Guidelines.md); no tracing subscriber is installed.
    #[allow(clippy::disallowed_methods)]
    fn drop(&mut self) {
        if std::thread::panicking() {
            let size = fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
            eprintln!("test log: {} ({size} bytes)", self.path.display());
        }
    }
}

// =============================================================================
// Two real servers
// =============================================================================

struct RunningServer {
    base_url: String,
    handle: JoinHandle<()>,
}

impl Drop for RunningServer {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

async fn wait_for_health(base_url: &str) {
    let client = reqwest::Client::new();
    let healthz = format!("{base_url}/api/v1/healthz");
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Ok(response) = client.get(&healthz).send().await {
            if response.status().is_success() {
                return;
            }
        }
        assert!(
            Instant::now() < deadline,
            "server did not become healthy at {healthz}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// Server state over a per-test SQLite file; no task execution.
async fn server_state(temp: &Path) -> anyhow::Result<AppState> {
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse()?,
        database_path: temp.join("rest.sqlite").to_string_lossy().to_string(),
        recordings_dir: Some(temp.join("recordings")),
        enable_cors: true,
        ..ServerConfig::default()
    };
    let deps = DefaultServerDependencies::new_read_only(config).await?;
    let (state, abort_handles) = deps.into_state_with_abort_handles();
    assert!(
        abort_handles.is_empty(),
        "read-only dependencies start no task execution"
    );
    Ok(state)
}

async fn start_server(state: AppState) -> anyhow::Result<RunningServer> {
    let mut config = state.config.clone();
    config.bind_addr = "127.0.0.1:0".parse()?;
    let server = Server::with_state(config, state).await?;
    let bound = server.bind().await?;
    let base_url = format!("http://{}", bound.local_addr());
    let handle = tokio::spawn(async move {
        bound.serve().await.expect("server should run");
    });
    wait_for_health(&base_url).await;
    Ok(RunningServer { base_url, handle })
}

/// The launched environment: a full Agent Harbor server at `target_rest_url`
/// (see the header's "Mocks").
struct HandoffTargetLauncher {
    target_rest_url: String,
    target_workspace: PathBuf,
}

#[async_trait]
impl ProviderNativeImageLauncher for HandoffTargetLauncher {
    async fn launch_image_starting_point(
        &self,
        _request: ProviderNativeImageLaunchRequest,
    ) -> anyhow::Result<ProviderNativeImageLaunchOutcome> {
        Ok(ProviderNativeImageLaunchOutcome::remote_rest_access_point(
            self.target_rest_url.clone(),
            self.target_workspace.to_string_lossy().to_string(),
        ))
    }
}

/// Record the Layer-4 image starting point the hand-off launches from.
async fn record_handoff_starting_point(state: &AppState) -> anyhow::Result<()> {
    let tenant = TenantContext::default();
    StartingPointStore::new(state.db.pool(), &tenant)
        .record_layer4_branch_starting_point_artifact(
            &RecordLayer4BranchStartingPointArtifactParams {
                repo_url: HANDOFF_REPO_URL.to_string(),
                resolved_source_commit: HANDOFF_COMMIT.to_string(),
                source_ref: Some("refs/heads/main".to_string()),
                recipe_cache_key: "handoff-extensions-recipe".to_string(),
                recipe_name: "handoff-extensions".to_string(),
                mode: "clean".to_string(),
                parent_artifact_identity: "handoff-extensions-parent".to_string(),
                artifact_kind: StartingPointArtifactKind::OciImage,
                provider: "docker".to_string(),
                provider_reference: "agent-harbor-handoff-extensions:test".to_string(),
                provider_metadata: Default::default(),
                execution_environment: StartingPointExecutionEnvironment {
                    kind: StartingPointExecutionEnvironmentKind::Devcontainer,
                    name: "devcontainer".to_string(),
                },
                architecture: StartingPointArchitecture::current(),
                size_bytes: 4096,
                actual_size_bytes: Some(2048),
                logical_size_bytes: Some(4096),
                build_duration: Duration::from_millis(10),
                created_at: chrono::Utc::now(),
            },
        )
        .await?;
    Ok(())
}

/// The selection the tests hand off: a connector-style `--with` with a pinned
/// version and a per-task option, a bare `--with`, a `--without`, and a
/// role's selection. `option_len` sizes the option value (to push the bundle
/// over the cap).
fn selection(option_len: usize) -> ExtensionsRequest {
    let mut pinned = ExtensionsWithEntry::from("stripe-finance@1.2.0".to_string());
    pinned.options = Some(BTreeMap::from([(
        "window".to_string(),
        "w".repeat(option_len.max(1)),
    )]));
    ExtensionsRequest {
        with: vec![pinned, ExtensionsWithEntry::name("repo-stats")],
        without: vec!["spec-review".to_string()],
        roles: BTreeMap::from([(
            "reviewer".to_string(),
            RoleExtensionsRequest {
                with: vec![ExtensionsWithEntry::name("gamma")],
                without: Vec::new(),
            },
        )]),
    }
}

/// The image-backed task the user starts, so the executor hands it off.
fn handoff_task_request(workspace: &Path, extras: ExtensionsRequest) -> CreateTaskRequest {
    CreateTaskRequest {
        execution_profile: None,
        budget: None,
        org_id: None,
        project_id: None,
        prompt: "categorize the uncategorized Stripe charges".to_string(),
        repo: RepoConfig {
            mode: RepoMode::Git,
            url: Some(url::Url::parse(HANDOFF_REPO_URL).expect("valid repo URL")),
            branch: Some("main".to_string()),
            commit: Some(HANDOFF_COMMIT.to_string()),
        },
        runtime: RuntimeConfig {
            runtime_type: RuntimeType::Devcontainer,
            devcontainer_path: None,
            resources: None,
        },
        workspace: None,
        workspace_path: Some(workspace.to_string_lossy().to_string()),
        working_copy_mode: Some("in_place".to_string()),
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
        extensions: Some(extras),
        manager: None,
        labels: HashMap::new(),
        origin: None,
        webhooks: Vec::new(),
        fleet: None,
        from_snapshot: Some("clean".to_string()),
        context_files: None,
        task_context_files: None,
        with_desktop: None,
        allow_desktop_sharing: false,
        parent_session_id: None,
        requires: Vec::new(),
        sub_session_launch: None,
        priority: None,
        origin_front_end: None,
        allowed_tools: None,
        completion_criteria: None,
    }
}

/// The two servers, and what a test reads from them.
struct Handoff {
    _temps: (tempfile::TempDir, tempfile::TempDir),
    _target: RunningServer,
    _origin: RunningServer,
    target_store: Arc<dyn SessionStore>,
    origin_store: Arc<DatabaseSessionStore>,
    /// The originating session's id.
    session_id: String,
    /// The originating session's status once its launch ended.
    final_status: SessionStatus,
}

/// Start both servers, create the task on the originating one over REST and
/// start it through the production executor.
async fn hand_off(extras: ExtensionsRequest, log: &mut TestLog) -> anyhow::Result<Handoff> {
    let target_temp = tempfile::tempdir()?;
    let target_state = server_state(target_temp.path()).await?;
    let target_store = Arc::clone(&target_state.session_store);
    let target = start_server(target_state).await?;
    let target_workspace = target_temp.path().join("workspace");
    fs::create_dir_all(&target_workspace)?;

    let origin_temp = tempfile::tempdir()?;
    let mut state = server_state(origin_temp.path()).await?;
    record_handoff_starting_point(&state).await?;
    // One session store for the REST handlers and the executor (the store
    // caches what the create request asked for).
    let origin_store = Arc::new(DatabaseSessionStore::new(Arc::clone(&state.db)));
    state.session_store = origin_store.clone() as Arc<dyn SessionStore>;
    state.background_session_store = origin_store.clone() as Arc<dyn SessionStore>;
    let executor = Arc::new(
        TaskExecutor::new(Arc::clone(&state.db), Arc::clone(&origin_store), None)
            .with_provider_native_image_launcher(Arc::new(HandoffTargetLauncher {
                target_rest_url: target.base_url.clone(),
                target_workspace,
            }))
            .with_remote_rest_task_dispatcher(Arc::new(RestClientRemoteRestTaskDispatcher::new(
                AuthConfig::default(),
            )))
            .with_remote_rest_handoff_cleanup_poll_interval(Duration::from_millis(100)),
    );
    state.task_controller = Some(executor.clone() as Arc<dyn TaskController>);
    let origin = start_server(state).await?;

    let workspace = origin_temp.path().join("workspace");
    fs::create_dir_all(&workspace)?;
    let client = RestClient::from_url(&origin.base_url, AuthConfig::default())?;
    let task = client.create_task(&handoff_task_request(&workspace, extras)).await?;
    let session_id = task.session_ids.first().cloned().expect("session id");
    log.record(format!(
        "origin={} target={} task={} session={session_id}",
        origin.base_url, target.base_url, task.task_id
    ));
    // The task controller may already have claimed and started the session
    // when the create request answered (then this call returns at once), so
    // the launch's outcome is read from the session's own record: it ends
    // `completed` once handed off and `failed` when the hand-off is refused.
    let started = executor.start_task(&session_id).await;
    log.record(format!("start_task -> {started:?}"));
    let deadline = Instant::now() + Duration::from_secs(30);
    let final_status = loop {
        let session = origin_store
            .get_session(&session_id)
            .await?
            .expect("the originating session exists");
        log.record(format!(
            "origin status {:?}, stored extras {:?}",
            session.session.status,
            session.extensions_request.as_ref().map(|stored| match stored {
                StoredExtensionsRequest::Request { request } =>
                    ah_extensions::handoff::describe_selection(request),
                StoredExtensionsRequest::Unreadable { error } => format!("unreadable: {error}"),
            })
        ));
        if session.session.status.is_terminal() {
            break session.session.status;
        }
        anyhow::ensure!(
            Instant::now() < deadline,
            "the originating session's launch did not end: {:?}",
            session.session.status
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    Ok(Handoff {
        _temps: (origin_temp, target_temp),
        _target: target,
        _origin: origin,
        target_store,
        origin_store,
        session_id,
        final_status,
    })
}

impl Handoff {
    async fn origin_events(&self) -> anyhow::Result<Vec<SessionEvent>> {
        self.origin_store.get_session_events(&self.session_id).await
    }

    /// The error messages recorded on the originating session.
    async fn origin_errors(&self) -> anyhow::Result<Vec<String>> {
        Ok(self
            .origin_events()
            .await?
            .iter()
            .filter_map(|event| match event {
                SessionEvent::Error(error) => {
                    Some(String::from_utf8_lossy(&error.message).into_owned())
                }
                _ => None,
            })
            .collect())
    }

    /// Every session the target server holds.
    async fn target_sessions(&self) -> anyhow::Result<Vec<String>> {
        Ok(self
            .target_store
            .list_sessions(&FilterQuery::default())
            .await?
            .into_iter()
            .map(|session| session.id)
            .collect())
    }

    /// The remote session ids of the hand-off's delegation event.
    async fn delegated_session_ids(&self) -> anyhow::Result<Vec<String>> {
        Ok(self
            .origin_events()
            .await?
            .iter()
            .find_map(|event| match event {
                SessionEvent::Delegation(delegation) => delegation
                    .payload
                    .as_deref()
                    .and_then(|payload| serde_json::from_slice::<Value>(payload).ok())
                    .and_then(|payload| {
                        payload["remoteSessionIds"].as_array().map(|ids| {
                            ids.iter().filter_map(|id| id.as_str().map(str::to_string)).collect()
                        })
                    }),
                _ => None,
            })
            .unwrap_or_default())
    }
}

/// The hand-off delivers the selection: the target server's task records the
/// selection the originating task was created with, field for field, so the
/// target's own launch resolves the same effective set. Fails while the
/// hand-off sends `extensions: None`.
///
/// @spec platform/specs/Third-Party-Web-Integration.md (rule 11, decision 13)
/// @spec specs/Department-SaaS-Connectors.md (M8 item 8)
#[tokio::test(flavor = "multi_thread")]
async fn a_remote_rest_handoff_delivers_the_tasks_extension_selection() -> anyhow::Result<()> {
    let mut log = TestLog::new("delivers");
    let extras = selection(8);
    let handoff = hand_off(extras.clone(), &mut log).await?;
    log.record(format!(
        "origin events: {:?}",
        handoff.origin_events().await?
    ));
    assert_eq!(
        handoff.final_status,
        SessionStatus::Completed,
        "the task is handed off"
    );

    let remote_sessions = handoff.delegated_session_ids().await?;
    log.record(format!("remote sessions: {remote_sessions:?}"));
    assert_eq!(remote_sessions.len(), 1, "one session handed off");
    let remote = handoff
        .target_store
        .get_session(&remote_sessions[0])
        .await?
        .expect("the target server holds the handed-off session");
    log.record(format!("target extras: {:?}", remote.extensions_request));
    match remote.extensions_request {
        Some(StoredExtensionsRequest::Request { request }) => assert_eq!(
            request, extras,
            "the target task must carry the originating task's selection unchanged"
        ),
        other => panic!("the target task carries no Extension selection: {other:?}"),
    }
    Ok(())
}

/// A selection whose bundle (the target's `extensions`, as serialized into the
/// request) is over 1 MiB is refused before anything is sent: the originating
/// session fails naming the selection and the cap, and the target server
/// holds no session.
///
/// @spec platform/specs/Third-Party-Web-Integration.md (rule 11, decision 20)
#[tokio::test(flavor = "multi_thread")]
async fn a_remote_rest_handoff_whose_extension_bundle_is_over_one_mib_is_refused_before_anything_is_sent()
-> anyhow::Result<()> {
    let mut log = TestLog::new("over-one-mib");
    let extras = selection(ONE_MIB);
    assert!(serde_json::to_vec(&extras)?.len() > ONE_MIB);
    let handoff = hand_off(extras, &mut log).await?;
    let errors = handoff.origin_errors().await?;
    log.record(format!("origin errors: {errors:?}"));
    assert_eq!(
        handoff.final_status,
        SessionStatus::Failed,
        "the hand-off must be refused"
    );
    assert!(
        errors.iter().any(|message| message.contains("stripe-finance@1.2.0")
            && message.contains("1048576")
            && message.contains("1 MiB")),
        "the refusal names the selection and the cap: {errors:?}"
    );
    assert!(
        errors.iter().all(|message| !message.contains("wwwwwwww")),
        "an option value is not echoed into the refusal"
    );
    assert_eq!(
        handoff.target_sessions().await?,
        Vec::<String>::new(),
        "nothing reaches the target"
    );
    Ok(())
}

/// A session under a third-party grant is not handed off to a remote REST
/// target: it fails naming the grant and the rule, and the target server
/// holds no session. The same task without the grant is handed off with its
/// selection (`a_remote_rest_handoff_delivers_the_tasks_extension_selection`).
///
/// @spec platform/specs/Third-Party-Web-Integration.md (rule 11, decision 18)
#[test]
fn a_session_under_a_third_party_grant_is_refused_a_remote_rest_handoff_before_anything_is_sent()
-> anyhow::Result<()> {
    // SAFETY: set before the runtime, and so before any other thread, exists
    // (see the header).
    unsafe {
        std::env::set_var("AH_THIRD_PARTY_GRANT", "1");
    }
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?
        .block_on(refused_under_a_third_party_grant())
}

async fn refused_under_a_third_party_grant() -> anyhow::Result<()> {
    let mut log = TestLog::new("third-party-grant");
    let handoff = hand_off(selection(8), &mut log).await?;
    let errors = handoff.origin_errors().await?;
    log.record(format!("origin errors: {errors:?}"));
    assert_eq!(
        handoff.final_status,
        SessionStatus::Failed,
        "the hand-off must be refused"
    );
    assert!(
        errors.iter().any(|message| message.contains("third-party grant")
            && message.contains("decision 18")
            && message.contains("not handed off to a remote REST target")),
        "the refusal names the grant and the rule: {errors:?}"
    );
    assert_eq!(
        handoff.target_sessions().await?,
        Vec::<String>::new(),
        "nothing reaches the target"
    );
    Ok(())
}
