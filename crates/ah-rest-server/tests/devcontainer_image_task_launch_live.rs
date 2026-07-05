// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Live executor coverage for image-backed devcontainer task launches.
//!
//! This test intentionally requires a working Docker or Podman runtime. A
//! graceful runtime-unavailable skip would not validate the real provider-native
//! devcontainer/OCI launch, remote REST handoff, and retained-container cleanup
//! path this file exists to cover.

use std::collections::HashMap;
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use ah_devcontainer::bootstrap::BootstrapConfig;
use ah_domain_types::starting_point::{
    StartingPointArchitecture, StartingPointArtifactKind, StartingPointExecutionEnvironment,
    StartingPointExecutionEnvironmentKind,
};
use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild};
use ah_local_db::{
    Database, RecordLayer4BranchStartingPointArtifactParams, StartingPointRecord,
    StartingPointStore, TenantContext,
};
use ah_rest_api_contract::{
    CreateTaskRequest, CreateTaskResponse, OutputConfig, RepoConfig, RepoMode, RuntimeConfig,
    RuntimeType, SessionEvent, SessionStatus, TaskLinks,
};
use ah_rest_server::devcontainer_image_launcher::DevcontainerOciImageLauncher;
use ah_rest_server::executor::{
    RemoteRestTaskDispatcher, RestClientRemoteRestTaskDispatcher, TaskExecutor,
};
use ah_rest_server::models::{DatabaseSessionStore, SessionStore};
use anyhow::{Context, Result};
use async_trait::async_trait;
use serde_json::Value;
use tokio::sync::{Mutex, Notify};
use tokio::time::{sleep, timeout};

mod support;

use support::devcontainer_live::{
    ContainerCleanupGuard, TestLog, assert_host_health_reachable, build_live_contract_rest_image,
    build_live_shim_image, container_exists, detect_runtime_binary, reserve_loopback_port,
    wait_for_container_absent,
};

const CLEANUP_COMPLETED_KIND: &str = "remote_rest_handoff_cleanup_completed";
const CONTRACT_TARGET_CREATE_TASK_PATH: &str = "/tmp/ah-contract-target/last-create-task.json";
const CONTRACT_TARGET_CREATE_TASK_RESPONSE_PATH: &str =
    "/tmp/ah-contract-target/last-create-task-response.json";
const CONTRACT_TARGET_STATUS_READ_COUNT_PATH: &str = "/tmp/ah-contract-target/status-read-count";
const CONTRACT_TARGET_TERMINAL_MARKER_PATH: &str = "/tmp/ah-contract-target/complete";

#[derive(Clone)]
struct CapturedRemoteRestTaskDispatch {
    target_rest_url: String,
    request: CreateTaskRequest,
}

struct FakeRemoteRestTaskDispatcher {
    remote_task_id: String,
    remote_session_ids: Vec<String>,
    requests: Mutex<Vec<CapturedRemoteRestTaskDispatch>>,
    statuses: Mutex<HashMap<String, SessionStatus>>,
    status_read_counts: Mutex<HashMap<String, usize>>,
    dispatch_notify: Notify,
    status_read_notify: Notify,
}

impl FakeRemoteRestTaskDispatcher {
    fn new(
        remote_task_id: impl Into<String>,
        remote_session_id: impl Into<String>,
        initial_status: SessionStatus,
    ) -> Arc<Self> {
        let remote_session_id = remote_session_id.into();
        Arc::new(Self {
            remote_task_id: remote_task_id.into(),
            remote_session_ids: vec![remote_session_id.clone()],
            requests: Mutex::new(Vec::new()),
            statuses: Mutex::new(HashMap::from([(remote_session_id, initial_status)])),
            status_read_counts: Mutex::new(HashMap::new()),
            dispatch_notify: Notify::new(),
            status_read_notify: Notify::new(),
        })
    }

    async fn requests(&self) -> Vec<CapturedRemoteRestTaskDispatch> {
        self.requests.lock().await.clone()
    }

    async fn set_session_status(&self, session_id: &str, status: SessionStatus) {
        self.statuses.lock().await.insert(session_id.to_string(), status);
    }

    async fn status_read_count(&self, session_id: &str) -> usize {
        self.status_read_counts
            .lock()
            .await
            .get(session_id)
            .copied()
            .unwrap_or_default()
    }

    async fn wait_for_dispatches(
        &self,
        expected_count: usize,
        log: &TestLog,
    ) -> Result<Vec<CapturedRemoteRestTaskDispatch>> {
        timeout(Duration::from_secs(5), async {
            loop {
                let requests = self.requests().await;
                if requests.len() >= expected_count {
                    return requests;
                }
                self.dispatch_notify.notified().await;
            }
        })
        .await
        .with_context(|| {
            format!(
                "remote REST create-task dispatch was not observed {expected_count} time(s); {}",
                log.context()
            )
        })
    }

    async fn wait_for_status_reads(
        &self,
        session_id: &str,
        expected_reads: usize,
        log: &TestLog,
    ) -> Result<usize> {
        timeout(Duration::from_secs(8), async {
            loop {
                let count = self.status_read_count(session_id).await;
                if count >= expected_reads {
                    return count;
                }
                self.status_read_notify.notified().await;
            }
        })
        .await
        .with_context(|| {
            format!(
                "remote session '{session_id}' status was not read {expected_reads} time(s); {}",
                log.context()
            )
        })
    }
}

#[async_trait]
impl RemoteRestTaskDispatcher for FakeRemoteRestTaskDispatcher {
    async fn dispatch_create_task(
        &self,
        target_rest_url: &str,
        request: CreateTaskRequest,
    ) -> Result<CreateTaskResponse> {
        self.requests.lock().await.push(CapturedRemoteRestTaskDispatch {
            target_rest_url: target_rest_url.to_string(),
            request,
        });
        self.dispatch_notify.notify_waiters();

        Ok(CreateTaskResponse {
            task_id: self.remote_task_id.clone(),
            session_ids: self.remote_session_ids.clone(),
            status: SessionStatus::Running,
            links: TaskLinks {
                self_link: format!("/api/v1/tasks/{}", self.remote_task_id),
                events: format!("/api/v1/tasks/{}/events", self.remote_task_id),
                logs: format!("/api/v1/tasks/{}/logs", self.remote_task_id),
            },
            fleet: None,
            phase: None,
            executive_summary: None,
            elapsed_ms: None,
        })
    }

    async fn get_session_status(
        &self,
        _target_rest_url: &str,
        session_id: &str,
    ) -> Result<SessionStatus> {
        {
            let mut counts = self.status_read_counts.lock().await;
            *counts.entry(session_id.to_string()).or_default() += 1;
        }
        self.status_read_notify.notify_waiters();

        self.statuses.lock().await.get(session_id).cloned().with_context(|| {
            format!("synthetic status for remote session '{session_id}' is not configured")
        })
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn devcontainer_oci_image_task_launch_live_cleans_retained_container_after_remote_terminal()
-> Result<()> {
    let mut log = TestLog::new(
        "devcontainer-image-task-launch-live",
        "devcontainer_oci_image_task_launch_live_cleans_retained_container_after_remote_terminal",
    );
    let runtime = detect_runtime_binary().with_context(|| {
        format!(
            "live task launch requires working Docker or Podman; {}",
            log.context()
        )
    })?;
    log.record(format!("runtime={runtime}"));

    let run_id = uuid::Uuid::new_v4().simple().to_string();
    let image_tag = format!("agent-harbor-devcontainer-task-live:{run_id}");
    let repo_url = format!("https://example.test/live-devcontainer-task-{run_id}.git");
    let source_commit = format!("live-devcontainer-task-{run_id}");
    let access_point_port = reserve_loopback_port()?;
    let remote_task_id = format!("remote-task-{run_id}");
    let remote_session_id = format!("remote-session-{run_id}");
    log.record(format!(
        "run_id={run_id} image_tag={image_tag} repo_url={repo_url} source_commit={source_commit} access_point_port={access_point_port} remote_task_id={remote_task_id} remote_session_id={remote_session_id}"
    ));

    let _image_guard = build_live_shim_image(runtime, &image_tag, &mut log)?;

    let db = Arc::new(Database::open_in_memory().await?);
    let tenant = TenantContext::default();
    let starting_point = record_live_layer4_starting_point(
        Arc::clone(&db),
        &tenant,
        runtime,
        &image_tag,
        &repo_url,
        &source_commit,
        &run_id,
    )
    .await?;
    log.record(format!(
        "starting_point_id={} artifact_identity={:?}",
        starting_point.id, starting_point.artifact_identity
    ));

    let source_workspace = tempfile::tempdir().context("create source workspace")?;
    let session_store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    let launcher = Arc::new(DevcontainerOciImageLauncher::new().with_bootstrap_config(
        BootstrapConfig {
            access_point_port,
            ..BootstrapConfig::default()
        },
    ));
    let registry = launcher.retained_launch_registry();
    let dispatcher = FakeRemoteRestTaskDispatcher::new(
        remote_task_id.clone(),
        remote_session_id.clone(),
        SessionStatus::Running,
    );
    let executor = TaskExecutor::new(Arc::clone(&db), Arc::clone(&session_store), None)
        .with_provider_native_image_launcher(launcher.clone())
        .with_remote_rest_task_dispatcher(dispatcher.clone());
    let request = create_live_task_request(
        &repo_url,
        &source_commit,
        source_workspace.path(),
        Some("clean".to_string()),
    );
    let session_ids = session_store.create_session(&request).await?;
    assert_eq!(
        session_ids.len(),
        1,
        "live task launch should create one source session. {}",
        log.context()
    );
    let session_id = session_ids[0].clone();
    log.record(format!("source_session_id={session_id}"));

    executor
        .start_task(&session_id)
        .await
        .with_context(|| format!("start_task failed; {}", log.context()))?;

    let dispatches = dispatcher.wait_for_dispatches(1, &log).await?;
    assert_eq!(
        dispatches.len(),
        1,
        "executor should dispatch exactly one remote REST task. {}",
        log.context()
    );

    let infos = registry.launch_infos().await;
    assert_eq!(
        infos.len(),
        1,
        "devcontainer OCI launcher should retain one live launch after dispatch. {}",
        log.context()
    );
    let info = infos[0].clone();
    log.record(format!("retained_launch_info={info:?}"));
    let mut container_guard = ContainerCleanupGuard::new(runtime, info.container_name.clone());

    let dispatch = &dispatches[0];
    assert_eq!(
        dispatch.target_rest_url,
        info.target_rest_url,
        "remote dispatch should target the real launched access point. {}",
        log.context()
    );
    assert_eq!(
        dispatch.request.workspace_path.as_deref(),
        Some("/workspace"),
        "delegated task must run inside the launched image workspace. {}",
        log.context()
    );
    assert_eq!(
        dispatch.request.working_copy_mode.as_deref(),
        Some("in_place"),
        "delegated task must use in-place mode inside the target environment. {}",
        log.context()
    );
    assert_eq!(
        dispatch.request.from_snapshot,
        None,
        "delegated target task should not recursively request the source starting point. {}",
        log.context()
    );
    assert_eq!(
        dispatch.request.runtime.runtime_type,
        RuntimeType::Devcontainer,
        "delegated task should preserve the requested runtime type. {}",
        log.context()
    );
    assert_eq!(
        dispatch.request.repo.commit.as_deref(),
        Some(source_commit.as_str()),
        "delegated task should preserve the source commit. {}",
        log.context()
    );

    assert_host_health_reachable(&info.target_rest_url, &mut log).await?;
    let running_status_reads =
        dispatcher.wait_for_status_reads(&remote_session_id, 1, &log).await?;
    log.record(format!("running_status_reads={running_status_reads}"));
    assert!(
        container_exists(runtime, &info.container_name)?,
        "retained devcontainer should still exist while remote session is running. {}",
        log.context()
    );
    assert_eq!(
        registry.len().await,
        1,
        "retained launch should remain registered while remote session is running. {}",
        log.context()
    );
    let events_before_terminal = session_store.get_session_events(&session_id).await?;
    assert!(
        !cleanup_completed_event_seen(
            &events_before_terminal,
            &info.target_rest_url,
            &remote_task_id,
            &remote_session_id
        ),
        "cleanup completion event must not be recorded while remote session is still running. events={events_before_terminal:?}; {}",
        log.context()
    );

    dispatcher
        .set_session_status(&remote_session_id, SessionStatus::Completed)
        .await;
    let events = wait_for_cleanup_completed_event(
        &session_store,
        &session_id,
        &info.target_rest_url,
        &remote_task_id,
        &remote_session_id,
        &log,
    )
    .await?;
    assert!(
        wait_for_container_absent(runtime, info.container_name.as_str()).await?,
        "retained devcontainer should be absent after remote terminal cleanup. {}",
        log.context()
    );
    assert_eq!(
        registry.len().await,
        0,
        "retained launch registry should be empty after cleanup. {}",
        log.context()
    );
    container_guard.disarm();

    let final_status_reads = dispatcher.status_read_count(&remote_session_id).await;
    log.record(format!(
        "final_status_reads={final_status_reads} event_count={} target_rest_url={} container_name={}",
        events.len(),
        info.target_rest_url,
        info.container_name
    ));
    assert!(
        final_status_reads > running_status_reads,
        "cleanup monitor should read remote status again after the remote session becomes terminal. {}",
        log.context()
    );

    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn devcontainer_oci_image_task_launch_live_uses_production_rest_client_contract_target()
-> Result<()> {
    let mut log = TestLog::new(
        "devcontainer-image-task-launch-live",
        "devcontainer_oci_image_task_launch_live_uses_production_rest_client_contract_target",
    );
    let runtime = detect_runtime_binary().with_context(|| {
        format!(
            "live production-client task launch requires working Docker or Podman; {}",
            log.context()
        )
    })?;
    log.record(format!("runtime={runtime}"));

    let run_id = uuid::Uuid::new_v4().simple().to_string();
    let image_tag = format!("agent-harbor-devcontainer-rest-contract-live:{run_id}");
    let repo_url = format!("https://example.test/live-devcontainer-rest-contract-{run_id}.git");
    let source_commit = format!("live-devcontainer-rest-contract-{run_id}");
    let access_point_port = reserve_loopback_port()?;
    log.record(format!(
        "run_id={run_id} image_tag={image_tag} repo_url={repo_url} source_commit={source_commit} access_point_port={access_point_port}"
    ));

    let _image_guard = build_live_contract_rest_image(runtime, &image_tag, &mut log)?;

    let db = Arc::new(Database::open_in_memory().await?);
    let tenant = TenantContext::default();
    let starting_point = record_live_layer4_starting_point(
        Arc::clone(&db),
        &tenant,
        runtime,
        &image_tag,
        &repo_url,
        &source_commit,
        &run_id,
    )
    .await?;
    log.record(format!(
        "starting_point_id={} artifact_identity={:?}",
        starting_point.id, starting_point.artifact_identity
    ));

    let source_workspace = tempfile::tempdir().context("create source workspace")?;
    let session_store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    let launcher = Arc::new(DevcontainerOciImageLauncher::new().with_bootstrap_config(
        BootstrapConfig {
            access_point_port,
            ..BootstrapConfig::default()
        },
    ));
    let registry = launcher.retained_launch_registry();
    let dispatcher: Arc<dyn RemoteRestTaskDispatcher> =
        Arc::new(RestClientRemoteRestTaskDispatcher::default());
    let executor = TaskExecutor::new(Arc::clone(&db), Arc::clone(&session_store), None)
        .with_provider_native_image_launcher(launcher.clone())
        .with_remote_rest_task_dispatcher(dispatcher);
    let request = create_live_task_request(
        &repo_url,
        &source_commit,
        source_workspace.path(),
        Some("clean".to_string()),
    );
    let session_ids = session_store.create_session(&request).await?;
    assert_eq!(
        session_ids.len(),
        1,
        "live production-client task launch should create one source session. {}",
        log.context()
    );
    let session_id = session_ids[0].clone();
    log.record(format!("source_session_id={session_id}"));

    executor.start_task(&session_id).await.with_context(|| {
        format!(
            "start_task with production REST client failed; {}",
            log.context()
        )
    })?;

    let infos = registry.launch_infos().await;
    assert_eq!(
        infos.len(),
        1,
        "devcontainer OCI launcher should retain one live launch after production-client dispatch. {}",
        log.context()
    );
    let info = infos[0].clone();
    log.record(format!("retained_launch_info={info:?}"));
    let mut container_guard = ContainerCleanupGuard::new(runtime, info.container_name.clone());

    assert_host_health_reachable(&info.target_rest_url, &mut log).await?;

    let request_json = wait_for_contract_target_json_file(
        runtime,
        &info.container_name,
        CONTRACT_TARGET_CREATE_TASK_PATH,
        &log,
    )
    .await?;
    log.record(format!("contract_target_create_task={request_json}"));
    assert_eq!(
        request_json.get("workspace_path").and_then(Value::as_str),
        Some("/workspace"),
        "production client should delegate into the launched image workspace. {}",
        log.context()
    );
    assert_eq!(
        request_json.get("working_copy_mode").and_then(Value::as_str),
        Some("in_place"),
        "production client should force in-place execution inside the launched target. {}",
        log.context()
    );
    assert!(
        request_json.get("fromSnapshot").is_none(),
        "production client delegated request must not recursively request the source starting point. request={request_json}; {}",
        log.context()
    );
    assert_eq!(
        request_json
            .get("runtime")
            .and_then(|runtime| runtime.get("type"))
            .and_then(Value::as_str),
        Some("devcontainer"),
        "production client should preserve runtime type. {}",
        log.context()
    );
    assert_eq!(
        request_json
            .get("repo")
            .and_then(|repo| repo.get("commit"))
            .and_then(Value::as_str),
        Some(source_commit.as_str()),
        "production client should preserve source commit. {}",
        log.context()
    );
    assert_eq!(
        request_json
            .get("output")
            .and_then(|output| output.get("nonInteractive"))
            .and_then(Value::as_bool),
        Some(true),
        "delegated target task should run non-interactively. {}",
        log.context()
    );
    assert_eq!(
        request_json.get("agents").and_then(Value::as_array).map(Vec::len),
        Some(1),
        "delegated target task should contain one agent instance. {}",
        log.context()
    );

    let response_json = wait_for_contract_target_json_file(
        runtime,
        &info.container_name,
        CONTRACT_TARGET_CREATE_TASK_RESPONSE_PATH,
        &log,
    )
    .await?;
    log.record(format!(
        "contract_target_create_task_response={response_json}"
    ));
    assert_eq!(
        response_json.get("status").and_then(Value::as_str),
        Some("running"),
        "contract target should initially report a running remote task. {}",
        log.context()
    );
    let remote_task_id = response_json
        .get("task_id")
        .and_then(Value::as_str)
        .with_context(|| {
            format!(
                "contract target response missing task_id; {}",
                log.context()
            )
        })?
        .to_string();
    let remote_session_id = response_json
        .get("session_ids")
        .and_then(Value::as_array)
        .and_then(|ids| ids.first())
        .and_then(Value::as_str)
        .with_context(|| {
            format!(
                "contract target response missing first session_ids entry; {}",
                log.context()
            )
        })?
        .to_string();
    log.record(format!(
        "remote_task_id={remote_task_id} remote_session_id={remote_session_id}"
    ));

    let running_status_reads =
        wait_for_contract_target_status_reads(runtime, &info.container_name, 1, &log).await?;
    log.record(format!("running_status_reads={running_status_reads}"));
    assert!(
        container_exists(runtime, &info.container_name)?,
        "retained devcontainer should still exist while the production client observes the remote session as running. {}",
        log.context()
    );
    assert_eq!(
        registry.len().await,
        1,
        "retained launch should remain registered while the contract target is running. {}",
        log.context()
    );
    let events_before_terminal = session_store.get_session_events(&session_id).await?;
    assert!(
        !cleanup_completed_event_seen(
            &events_before_terminal,
            &info.target_rest_url,
            &remote_task_id,
            &remote_session_id
        ),
        "cleanup completion event must not be recorded while the contract target is still running. events={events_before_terminal:?}; {}",
        log.context()
    );

    mark_contract_target_terminal(runtime, &info.container_name, &log)?;

    let events = wait_for_cleanup_completed_event(
        &session_store,
        &session_id,
        &info.target_rest_url,
        &remote_task_id,
        &remote_session_id,
        &log,
    )
    .await?;
    assert!(
        wait_for_container_absent(runtime, info.container_name.as_str()).await?,
        "retained devcontainer should be absent after production-client terminal cleanup. {}",
        log.context()
    );
    assert_eq!(
        registry.len().await,
        0,
        "retained launch registry should be empty after production-client cleanup. {}",
        log.context()
    );
    container_guard.disarm();

    log.record(format!(
        "cleanup_event_count={} target_rest_url={} container_name={}",
        events.len(),
        info.target_rest_url,
        info.container_name
    ));

    Ok(())
}

async fn record_live_layer4_starting_point(
    db: Arc<Database>,
    tenant: &TenantContext,
    runtime: &str,
    image_tag: &str,
    repo_url: &str,
    source_commit: &str,
    run_id: &str,
) -> Result<StartingPointRecord> {
    let store = StartingPointStore::new(db.pool(), tenant);
    store
        .record_layer4_branch_starting_point_artifact(
            &RecordLayer4BranchStartingPointArtifactParams {
                repo_url: repo_url.to_string(),
                resolved_source_commit: source_commit.to_string(),
                source_ref: Some("refs/heads/main".to_string()),
                recipe_cache_key: format!("live-devcontainer-task-recipe-{run_id}"),
                recipe_name: "live-devcontainer-task-launch".to_string(),
                mode: "clean".to_string(),
                parent_artifact_identity: format!("live-devcontainer-parent-{run_id}"),
                artifact_kind: StartingPointArtifactKind::OciImage,
                provider: runtime.to_string(),
                provider_reference: image_tag.to_string(),
                provider_metadata: Default::default(),
                execution_environment: StartingPointExecutionEnvironment {
                    kind: StartingPointExecutionEnvironmentKind::Devcontainer,
                    name: "devcontainer".to_string(),
                },
                architecture: StartingPointArchitecture::current(),
                size_bytes: 4096,
                actual_size_bytes: Some(2048),
                logical_size_bytes: Some(4096),
                build_duration: Duration::from_millis(250),
                created_at: chrono::Utc::now(),
            },
        )
        .await
        .context("record live devcontainer Layer-4 starting-point artifact")
}

fn create_live_task_request(
    repo_url: &str,
    source_commit: &str,
    source_workspace: &std::path::Path,
    from_snapshot: Option<String>,
) -> CreateTaskRequest {
    CreateTaskRequest {
        tenant_id: None,
        project_id: Some("live-devcontainer-task-launch".to_string()),
        prompt: "live devcontainer OCI task launch".to_string(),
        repo: RepoConfig {
            mode: RepoMode::Git,
            url: Some(url::Url::parse(repo_url).expect("valid live repo URL")),
            branch: Some("main".to_string()),
            commit: Some(source_commit.to_string()),
        },
        runtime: RuntimeConfig {
            runtime_type: RuntimeType::Devcontainer,
            devcontainer_path: None,
            resources: None,
        },
        workspace: None,
        workspace_path: Some(source_workspace.to_string_lossy().to_string()),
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
            display_name: None,
            acp_stdio_launch_command: None,
        }],
        llm_provider: None,
        statistics: None,
        delivery: None,
        output: OutputConfig::default(),
        task_executor: None,
        labels: HashMap::new(),
        webhooks: Vec::new(),
        from_snapshot,
        context_files: None,
        task_context_files: None,
        fleet: None,
        with_desktop: None,
        allow_desktop_sharing: false,
        parent_session_id: None,
    }
}

async fn wait_for_cleanup_completed_event(
    session_store: &Arc<DatabaseSessionStore>,
    session_id: &str,
    target_rest_url: &str,
    remote_task_id: &str,
    remote_session_id: &str,
    log: &TestLog,
) -> Result<Vec<SessionEvent>> {
    timeout(Duration::from_secs(20), async {
        loop {
            let events = session_store.get_session_events(session_id).await?;
            if cleanup_completed_event_seen(
                &events,
                target_rest_url,
                remote_task_id,
                remote_session_id,
            ) {
                return anyhow::Ok(events);
            }
            sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .with_context(|| {
        format!(
            "cleanup completion event was not recorded for source session '{session_id}'; {}",
            log.context()
        )
    })?
}

fn cleanup_completed_event_seen(
    events: &[SessionEvent],
    target_rest_url: &str,
    remote_task_id: &str,
    remote_session_id: &str,
) -> bool {
    events.iter().any(|event| {
        let SessionEvent::Delegation(delegation) = event else {
            return false;
        };
        if std::str::from_utf8(&delegation.kind) != Ok(CLEANUP_COMPLETED_KIND) {
            return false;
        }
        let Some(payload) = delegation
            .payload
            .as_deref()
            .and_then(|bytes| std::str::from_utf8(bytes).ok())
            .and_then(|json| serde_json::from_str::<serde_json::Value>(json).ok())
        else {
            return false;
        };
        payload.get("targetRestUrl").and_then(|value| value.as_str()) == Some(target_rest_url)
            && payload.get("remoteTaskId").and_then(|value| value.as_str()) == Some(remote_task_id)
            && payload
                .get("remoteSessionIds")
                .and_then(|value| value.as_array())
                .is_some_and(|ids| ids.iter().any(|id| id.as_str() == Some(remote_session_id)))
    })
}

fn read_container_file_text(
    runtime: &str,
    container_name: &str,
    path: &str,
    log: &TestLog,
) -> Result<String> {
    container_exec_stdout(runtime, container_name, &["cat", path], log)
}

fn mark_contract_target_terminal(runtime: &str, container_name: &str, log: &TestLog) -> Result<()> {
    container_exec_stdout(
        runtime,
        container_name,
        &["touch", CONTRACT_TARGET_TERMINAL_MARKER_PATH],
        log,
    )?;
    Ok(())
}

fn container_exec_stdout(
    runtime: &str,
    container_name: &str,
    args: &[&str],
    log: &TestLog,
) -> Result<String> {
    let output = Command::new(runtime)
        .args(["exec", container_name])
        .args(args)
        .output()
        .with_context(|| {
            format!(
                "failed to execute `{runtime} exec {container_name} {}`; {}",
                args.join(" "),
                log.context()
            )
        })?;
    if !output.status.success() {
        anyhow::bail!(
            "`{runtime} exec {container_name} {}` failed with status {}; stdout:\n{}\nstderr:\n{}\n{}",
            args.join(" "),
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
            log.context()
        );
    }
    Ok(String::from_utf8_lossy(&output.stdout).to_string())
}

async fn wait_for_contract_target_json_file(
    runtime: &str,
    container_name: &str,
    path: &str,
    log: &TestLog,
) -> Result<Value> {
    timeout(Duration::from_secs(8), async {
        loop {
            if let Ok(text) = read_container_file_text(runtime, container_name, path, log) {
                if !text.trim().is_empty() {
                    let value = serde_json::from_str::<Value>(&text).with_context(|| {
                        format!("parse JSON from contract target file `{path}`; {}", log.context())
                    })?;
                    return Ok(value);
                }
            }
            sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .with_context(|| {
        format!(
            "contract target file `{path}` did not become readable in container `{container_name}`; {}",
            log.context()
        )
    })?
}

async fn wait_for_contract_target_status_reads(
    runtime: &str,
    container_name: &str,
    minimum_reads: u64,
    log: &TestLog,
) -> Result<u64> {
    timeout(Duration::from_secs(8), async {
        loop {
            if let Ok(text) = read_container_file_text(
                runtime,
                container_name,
                CONTRACT_TARGET_STATUS_READ_COUNT_PATH,
                log,
            ) {
                let reads = text.trim().parse::<u64>().with_context(|| {
                    format!(
                        "parse contract target status read count from `{}`; {}",
                        CONTRACT_TARGET_STATUS_READ_COUNT_PATH,
                        log.context()
                    )
                })?;
                if reads >= minimum_reads {
                    return Ok(reads);
                }
            }
            sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .with_context(|| {
        format!(
            "contract target did not observe {minimum_reads} production-client status read(s); {}",
            log.context()
        )
    })?
}
