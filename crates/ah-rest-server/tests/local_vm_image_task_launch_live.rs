// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Live executor coverage for image-backed local-VM task launches.
//!
//! This test intentionally requires a Linux host with working QEMU/KVM and an
//! explicit cloud-init-capable QCOW2 image. A missing image environment
//! variable is a test failure because the test exists to produce live M66
//! evidence, not a graceful skip.
//!
//! The delegated remote task is controlled by a fake dispatcher in this slice:
//! the shared QCOW2 image gives us a real guest AH REST health endpoint and
//! retained SSH tunnel, but it does not yet carry a deterministic target ACP
//! fixture for running a production `RestClientRemoteRestTaskDispatcher` target
//! session to terminal.

use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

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
    RuntimeType, SessionEvent, SessionStatus, StartingPointSelectionKind, TaskLinks,
};
use ah_rest_server::executor::{RemoteRestTaskDispatcher, TaskExecutor};
use ah_rest_server::local_vm_image_launcher::{LocalVmImageLauncher, TARGET_SSH_USER_METADATA_KEY};
use ah_rest_server::models::{DatabaseSessionStore, SessionStore};
use ah_vm::VmOrchestrator;
use anyhow::{Context, Result};
use async_trait::async_trait;
use tokio::sync::Mutex;
use tokio::time::{sleep, timeout};

mod support;

use support::local_vm_live::{
    TestLog, assert_loopback_http_url, live_image_path, scoped_qemu_orchestrator, scoped_vm_exists,
    wait_for_scoped_vm_absent, wait_for_target_health, wait_for_target_health_unreachable,
};

const CLEANUP_COMPLETED_KIND: &str = "remote_rest_handoff_cleanup_completed";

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
                sleep(Duration::from_millis(25)).await;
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
        timeout(Duration::from_secs(20), async {
            loop {
                let count = self.status_read_count(session_id).await;
                if count >= expected_reads {
                    return count;
                }
                sleep(Duration::from_millis(25)).await;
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

        self.statuses.lock().await.get(session_id).cloned().with_context(|| {
            format!("synthetic status for remote session '{session_id}' is not configured")
        })
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn local_vm_image_task_launch_live_cleans_retained_qemu_vm_after_remote_terminal()
-> Result<()> {
    let mut log = TestLog::new(
        "local-vm-image-task-launch-live",
        "local_vm_image_task_launch_live_cleans_retained_qemu_vm_after_remote_terminal",
    );

    let image = live_image_path(&mut log)?;
    let (orchestrator, _qemu_cleanup) = scoped_qemu_orchestrator(&mut log)?;

    let run_id = uuid::Uuid::new_v4().simple().to_string();
    let repo_url = format!("https://example.test/live-local-vm-task-{run_id}.git");
    let source_commit = format!("live-local-vm-task-{run_id}");
    let remote_task_id = format!("remote-task-{run_id}");
    let remote_session_id = format!("remote-session-{run_id}");
    log.record(format!(
        "run_id={run_id} image={} repo_url={repo_url} source_commit={source_commit} remote_task_id={remote_task_id} remote_session_id={remote_session_id}",
        image.display()
    ));

    let db = Arc::new(Database::open_in_memory().await?);
    let tenant = TenantContext::default();
    let starting_point = record_live_layer4_starting_point(
        Arc::clone(&db),
        &tenant,
        &image,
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
    let orchestrator_trait: Arc<dyn VmOrchestrator> = orchestrator.clone();
    let launcher = Arc::new(LocalVmImageLauncher::new(orchestrator_trait));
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
        starting_point.id.clone(),
    );
    let session_ids = session_store.create_session(&request).await?;
    assert_eq!(
        session_ids.len(),
        1,
        "live local-VM task launch should create one source session. {}",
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

    let internal = session_store
        .get_session(&session_id)
        .await?
        .with_context(|| format!("source session should remain persisted; {}", log.context()))?;
    assert_eq!(
        internal.session.status,
        SessionStatus::Completed,
        "{}",
        log.context()
    );
    let base_snapshot = internal.session.base_snapshot.as_ref().with_context(|| {
        format!(
            "local-VM handoff should preserve baseSnapshot; {}",
            log.context()
        )
    })?;
    assert_eq!(
        base_snapshot.kind,
        "starting-point-image",
        "{}",
        log.context()
    );
    assert_eq!(base_snapshot.id, starting_point.id, "{}", log.context());
    let selection = internal.session.starting_point_selection.as_ref().with_context(|| {
        format!(
            "local-VM handoff should preserve selected starting-point metadata; {}",
            log.context()
        )
    })?;
    assert_eq!(
        selection.kind,
        StartingPointSelectionKind::ImageBacked,
        "{}",
        log.context()
    );
    assert_eq!(
        selection.starting_point_id,
        starting_point.id,
        "{}",
        log.context()
    );
    assert_eq!(
        selection.selected_artifact_identity.as_deref(),
        Some(base_snapshot.content_id.as_str()),
        "{}",
        log.context()
    );

    let infos = registry.launch_infos().await;
    assert_eq!(
        infos.len(),
        1,
        "local-VM launcher should retain one live QEMU launch after dispatch. {}",
        log.context()
    );
    let info = infos[0].clone();
    log.record(format!("retained_launch_info={info:?}"));
    assert_eq!(
        info.session_id.as_deref(),
        Some(session_id.as_str()),
        "{}",
        log.context()
    );
    assert_eq!(info.provider, "qemu", "{}", log.context());
    assert_eq!(
        info.image_reference,
        image.display().to_string(),
        "{}",
        log.context()
    );
    assert_eq!(
        info.target_workspace_identity,
        "/workspace",
        "{}",
        log.context()
    );
    assert_loopback_http_url(&info.target_rest_url, &log)?;

    let vm_info = orchestrator
        .get_vm(&info.vm_id)
        .with_context(|| format!("retained QEMU VM should exist; {}", log.context()))?;
    log.record(format!("qemu_vm_info={vm_info:?}"));
    assert_eq!(vm_info.id, info.vm_id, "{}", log.context());

    let dispatch = &dispatches[0];
    assert_eq!(
        dispatch.target_rest_url,
        info.target_rest_url,
        "remote dispatch should target the real launched local-VM access point. {}",
        log.context()
    );
    assert_eq!(
        dispatch.request.workspace_path.as_deref(),
        Some("/workspace"),
        "delegated task must run inside the launched VM image workspace. {}",
        log.context()
    );
    assert_eq!(
        dispatch.request.working_copy_mode.as_deref(),
        Some("in_place"),
        "delegated task must use in-place mode inside the target VM environment. {}",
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
        RuntimeType::Local,
        "delegated task should preserve the requested runtime type. {}",
        log.context()
    );
    assert_eq!(
        dispatch.request.repo.url.as_ref().map(|url| url.as_str()),
        Some(repo_url.as_str()),
        "delegated task should preserve the source repo URL. {}",
        log.context()
    );
    assert_eq!(
        dispatch.request.repo.commit.as_deref(),
        Some(source_commit.as_str()),
        "delegated task should preserve the source commit. {}",
        log.context()
    );

    wait_for_target_health(&info.target_rest_url, &mut log).await?;
    let running_status_reads =
        dispatcher.wait_for_status_reads(&remote_session_id, 1, &log).await?;
    log.record(format!("running_status_reads={running_status_reads}"));
    assert!(
        scoped_vm_exists(&orchestrator, &info.vm_id)?,
        "retained QEMU VM should still exist while remote session is running. {}",
        log.context()
    );
    assert_eq!(
        registry.len().await,
        1,
        "retained local-VM launch should remain registered while remote session is running. {}",
        log.context()
    );
    let events_before_terminal = session_store.get_session_events(&session_id).await?;
    assert!(
        remote_rest_delegation_event_seen(
            &events_before_terminal,
            &info.target_rest_url,
            &remote_task_id,
            &remote_session_id
        ),
        "remote REST delegation event should be recorded after dispatch. events={events_before_terminal:?}; {}",
        log.context()
    );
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
    wait_for_scoped_vm_absent(&orchestrator, &info.vm_id, &mut log).await?;
    wait_for_target_health_unreachable(&info.target_rest_url, &mut log).await?;
    assert_eq!(
        registry.len().await,
        0,
        "retained local-VM launch registry should be empty after cleanup. {}",
        log.context()
    );
    let remaining_vms = orchestrator
        .list_vms()
        .with_context(|| format!("list scoped QEMU VMs after cleanup; {}", log.context()))?;
    assert!(
        remaining_vms.is_empty(),
        "scoped QEMU base dir should have no VMs after cleanup, found {remaining_vms:?}. {}",
        log.context()
    );

    let final_status_reads = dispatcher.status_read_count(&remote_session_id).await;
    log.record(format!(
        "final_status_reads={final_status_reads} event_count={} target_rest_url={} vm_id={}",
        events.len(),
        info.target_rest_url,
        info.vm_id
    ));
    assert!(
        final_status_reads > running_status_reads,
        "cleanup monitor should read remote status again after the remote session becomes terminal. {}",
        log.context()
    );

    Ok(())
}

async fn record_live_layer4_starting_point(
    db: Arc<Database>,
    tenant: &TenantContext,
    image: &Path,
    repo_url: &str,
    source_commit: &str,
    run_id: &str,
) -> Result<StartingPointRecord> {
    let image_size = std::fs::metadata(image)
        .with_context(|| format!("stat local-VM image {}", image.display()))?
        .len();
    let store = StartingPointStore::new(db.pool(), tenant);
    store
        .record_layer4_branch_starting_point_artifact(
            &RecordLayer4BranchStartingPointArtifactParams {
                repo_url: repo_url.to_string(),
                resolved_source_commit: source_commit.to_string(),
                source_ref: Some("refs/heads/main".to_string()),
                recipe_cache_key: format!("live-local-vm-task-recipe-{run_id}"),
                recipe_name: "live-local-vm-task-launch".to_string(),
                mode: "clean".to_string(),
                parent_artifact_identity: format!("live-local-vm-parent-{run_id}"),
                artifact_kind: StartingPointArtifactKind::LocalVmImage,
                provider: "qemu".to_string(),
                provider_reference: image.display().to_string(),
                provider_metadata: BTreeMap::from([(
                    TARGET_SSH_USER_METADATA_KEY.to_string(),
                    "agent".to_string(),
                )]),
                execution_environment: StartingPointExecutionEnvironment {
                    kind: StartingPointExecutionEnvironmentKind::LocalVm,
                    name: "qemu".to_string(),
                },
                architecture: StartingPointArchitecture::current(),
                size_bytes: image_size,
                actual_size_bytes: Some(image_size),
                logical_size_bytes: Some(image_size),
                build_duration: Duration::from_millis(250),
                created_at: chrono::Utc::now(),
            },
        )
        .await
        .context("record live local-VM Layer-4 starting-point artifact")
}

fn create_live_task_request(
    repo_url: &str,
    source_commit: &str,
    source_workspace: &Path,
    from_snapshot: String,
) -> CreateTaskRequest {
    CreateTaskRequest {
        tenant_id: None,
        project_id: Some("live-local-vm-task-launch".to_string()),
        prompt: "live local-VM image task launch".to_string(),
        repo: RepoConfig {
            mode: RepoMode::Git,
            url: Some(url::Url::parse(repo_url).expect("valid live repo URL")),
            branch: Some("main".to_string()),
            commit: Some(source_commit.to_string()),
        },
        runtime: RuntimeConfig {
            runtime_type: RuntimeType::Local,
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
        manager: None,
        labels: HashMap::new(),
        webhooks: Vec::new(),
        from_snapshot: Some(from_snapshot),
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
    timeout(Duration::from_secs(90), async {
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

fn remote_rest_delegation_event_seen(
    events: &[SessionEvent],
    target_rest_url: &str,
    remote_task_id: &str,
    remote_session_id: &str,
) -> bool {
    events.iter().any(|event| {
        let Some(payload) = delegation_payload(event) else {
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
        let Some(payload) = delegation_payload(event) else {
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

fn delegation_payload(event: &SessionEvent) -> Option<serde_json::Value> {
    let SessionEvent::Delegation(delegation) = event else {
        return None;
    };
    delegation
        .payload
        .as_deref()
        .and_then(|bytes| std::str::from_utf8(bytes).ok())
        .and_then(|json| serde_json::from_str::<serde_json::Value>(json).ok())
}
