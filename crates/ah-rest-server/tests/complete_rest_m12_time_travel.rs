// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use std::{
    collections::HashMap,
    fs::{self, File, metadata},
    io::Write,
    path::{Path, PathBuf},
    time::Duration,
};

use ah_core::EventStoragePolicy;
use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild};
use ah_rest_api_contract::{
    CreateSessionFsSnapshotRequest, CreateSessionMomentRequest, CreateTaskRequest, OutputConfig,
    RepoConfig, RepoMode, RuntimeConfig, RuntimeType, SessionBranchFromMomentRequest,
    SessionBranchRequest, SessionEvent, SessionFileQuery, SessionOrchestrationEvent,
    SessionRecordingQuery, SessionRecordingResponse, SessionSeekRequest, SessionStatus,
    SessionSummarizeRequest,
};
use ah_rest_client::{AuthConfig, RestClient};
use ah_rest_server::{
    Server, ServerConfig, dependencies::DefaultServerDependencies, state::AppState,
};
use tokio::task::JoinHandle;
use uuid::Uuid;

struct TestLog {
    path: PathBuf,
    file: File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let mut path = std::env::temp_dir();
        path.push(format!("ah-rest-m12-{name}-{}.log", Uuid::new_v4()));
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

struct RunningServer {
    base_url: String,
    handle: JoinHandle<()>,
}

impl RunningServer {
    async fn stop(self) {
        self.handle.abort();
        let _ = self.handle.await;
    }
}

async fn start_server(state: AppState) -> anyhow::Result<RunningServer> {
    let mut config = state.config.clone();
    config.bind_addr = "127.0.0.1:0".parse()?;
    config.enable_cors = true;

    let server = Server::with_state(config, state).await?;
    let bound = server.bind().await?;
    let addr = bound.local_addr();
    let base_url = format!("http://{addr}");
    let handle = tokio::spawn(async move {
        bound.serve().await.expect("server should run");
    });
    wait_for_health(&base_url).await;

    Ok(RunningServer { base_url, handle })
}

async fn wait_for_health(base_url: &str) {
    let client = reqwest::Client::new();
    let healthz = format!("{base_url}/api/v1/healthz");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);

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

fn sample_task_request(workspace: &Path, prompt: &str) -> CreateTaskRequest {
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

async fn create_m12_server(temp: &Path) -> anyhow::Result<RunningServer> {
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
        "M12 tests use read-only dependencies and should not start task execution"
    );
    start_server(state).await
}

async fn create_session_with_three_moments(
    client: &RestClient,
    workspace: &Path,
    prompt: &str,
) -> anyhow::Result<(String, String, String, String)> {
    fs::write(workspace.join("story.txt"), "base\n")?;
    let task = client.create_task(&sample_task_request(workspace, prompt)).await?;
    let session_id = task.session_ids.first().expect("session id").clone();

    let base = client
        .create_session_fs_snapshot(
            &session_id,
            &CreateSessionFsSnapshotRequest {
                label: Some("base".to_string()),
                description: Some("before the scripted edit".to_string()),
            },
        )
        .await?;

    fs::write(workspace.join("story.txt"), "base\nmidpoint\n")?;
    fs::write(workspace.join("midpoint-only.txt"), "visible at midpoint\n")?;
    let moment = client
        .create_session_moment(
            &session_id,
            &CreateSessionMomentRequest {
                label: Some("named midpoint".to_string()),
                description: Some("branchable user checkpoint".to_string()),
                type_: Some("checkpoint".to_string()),
            },
        )
        .await?;

    fs::write(workspace.join("story.txt"), "base\nmidpoint\nhead\n")?;
    fs::write(workspace.join("head-only.txt"), "visible only at head\n")?;
    let head = client
        .create_session_fs_snapshot(
            &session_id,
            &CreateSessionFsSnapshotRequest {
                label: Some("head".to_string()),
                description: Some("after the scripted edit".to_string()),
            },
        )
        .await?;

    Ok((session_id, base.id, moment.id, head.id))
}

#[tokio::test]
async fn test_legacy_launcher_session_can_create_manual_snapshot() -> anyhow::Result<()> {
    let mut log = TestLog::new("legacy-launcher-manual-snapshot");
    let temp = tempfile::tempdir()?;
    let workspace = temp.path().join("launcher-workspace");
    fs::create_dir_all(&workspace)?;
    fs::write(workspace.join("README.md"), "legacy launcher session\n")?;

    let server = create_m12_server(temp.path()).await?;
    let client = RestClient::from_url(&server.base_url, AuthConfig::default())?;
    let session_id = format!("legacy-launcher-{}", Uuid::new_v4());
    let recordings_dir = temp.path().join("recordings");
    let registry = ah_rest_server::ahr_events::AhrEventWriterRegistry::new(
        recordings_dir,
        EventStoragePolicy::AhrOnly,
    );
    let payload = serde_json::json!({
        "agent": AgentChoice {
            agent: AgentSoftwareBuild {
                software: AgentSoftware::Codex,
                version: "latest".to_string(),
            },
            model: "default".to_string(),
            count: 1,
            settings: HashMap::new(),
            display_name: None,
            acp_stdio_launch_command: None,
            tier: None,
        },
        "workspace_path": workspace.to_string_lossy(),
    });
    let metadata = SessionEvent::Orchestration(SessionOrchestrationEvent {
        kind: b"session_metadata".to_vec(),
        target_session_id: Some(session_id.as_bytes().to_vec()),
        description: None,
        payload: Some(serde_json::to_vec(&payload)?),
        timestamp: 1_700_000_000,
    });
    registry.write_event(&session_id, &metadata, 0)?;
    registry.write_event(
        &session_id,
        &SessionEvent::status(SessionStatus::Running, 1_700_000_001),
        1,
    )?;
    registry.flush_session(&session_id);

    let snapshot = client
        .create_session_fs_snapshot(
            &session_id,
            &CreateSessionFsSnapshotRequest {
                label: Some("manual probe".to_string()),
                description: Some("created for an AHR-only launcher session".to_string()),
            },
        )
        .await?;
    let snapshots = client.list_session_fs_snapshots(&session_id, None).await?;

    log.record(format!(
        "legacy session {session_id} snapshot {}",
        snapshot.id
    ));
    assert!(
        snapshots.snapshots.iter().any(|candidate| candidate.id == snapshot.id),
        "manual snapshot for AHR-only launcher session must be durable and listable"
    );

    server.stop().await;
    Ok(())
}

#[tokio::test]
async fn test_session_timeline_seek_round_trip() -> anyhow::Result<()> {
    let mut log = TestLog::new("seek-round-trip");
    let temp = tempfile::tempdir()?;
    let workspace = temp.path().join("workspace");
    fs::create_dir_all(&workspace)?;

    let server = create_m12_server(temp.path()).await?;
    let client = RestClient::from_url(&server.base_url, AuthConfig::default())?;
    let (session_id, base_snapshot_id, midpoint_moment_id, head_snapshot_id) =
        create_session_with_three_moments(&client, &workspace, "complete REST M12 seek round trip")
            .await?;

    let timeline = client.get_session_timeline(&session_id).await?;
    assert_eq!(timeline.session_id, session_id);
    assert!(timeline.fs_snapshots.iter().any(|snapshot| snapshot.id == base_snapshot_id));
    let midpoint = timeline
        .moments
        .iter()
        .find(|moment| moment.id == midpoint_moment_id)
        .expect("midpoint moment");
    let midpoint_snapshot_id =
        midpoint.fs_snapshot_id.as_ref().expect("midpoint fs snapshot").clone();
    log.record(format!(
        "session {session_id} base {base_snapshot_id} midpoint {midpoint_snapshot_id} head {head_snapshot_id}"
    ));

    let session_before_seek = client.get_session(&session_id).await?;
    let seek_midpoint = client
        .seek_session(
            &session_id,
            &SessionSeekRequest {
                moment_id: Some(midpoint_moment_id.clone()),
                pause_player: Some(true),
                mount_readonly: Some(true),
                ..Default::default()
            },
        )
        .await?;
    assert_eq!(seek_midpoint.workspace_view, "readonly");
    assert_eq!(seek_midpoint.snapshot_id, midpoint_snapshot_id);
    assert_eq!(
        fs::read_to_string(PathBuf::from(&seek_midpoint.mount_path).join("story.txt"))?,
        "base\nmidpoint\n"
    );
    assert!(!PathBuf::from(&seek_midpoint.mount_path).join("head-only.txt").exists());
    assert_eq!(
        fs::read_to_string(workspace.join("story.txt"))?,
        "base\nmidpoint\nhead\n",
        "seeking must not mutate the active workspace"
    );
    let session_after_seek = client.get_session(&session_id).await?;
    assert_eq!(
        session_after_seek.agentharborfs_branch_id, session_before_seek.agentharborfs_branch_id,
        "seeking must not retarget the active AgentHarborFS branch"
    );
    assert_eq!(
        session_after_seek.head_snapshot, session_before_seek.head_snapshot,
        "seeking must not move the active session head snapshot"
    );

    let midpoint_file = client
        .read_session_file_with_range(
            &session_id,
            "story.txt",
            None,
            Some(&SessionFileQuery {
                snapshot_id: Some(midpoint_snapshot_id.clone()),
            }),
        )
        .await?;
    assert_eq!(String::from_utf8(midpoint_file.bytes)?, "base\nmidpoint\n");

    let seek_head = client
        .seek_session(
            &session_id,
            &SessionSeekRequest {
                fs_snapshot_id: Some(head_snapshot_id.clone()),
                pause_player: Some(false),
                mount_readonly: Some(true),
                ..Default::default()
            },
        )
        .await?;
    assert_eq!(seek_head.snapshot_id, head_snapshot_id);
    assert_eq!(
        fs::read_to_string(PathBuf::from(&seek_head.mount_path).join("story.txt"))?,
        "base\nmidpoint\nhead\n"
    );
    assert_eq!(
        fs::read_to_string(workspace.join("story.txt"))?,
        "base\nmidpoint\nhead\n"
    );

    let snapshots = client.list_session_fs_snapshots(&session_id, None).await?;
    assert!(snapshots.total >= 3);
    let summary = client
        .summarize_session(
            &session_id,
            &SessionSummarizeRequest {
                prompt: Some("Fix JWT auth refactor".to_string()),
                max_length: Some(32),
                style: Some("kebab-case".to_string()),
            },
        )
        .await?;
    assert_eq!(summary.summary, "fix-jwt-auth-refactor");
    let summary_repeat = client
        .summarize_session(
            &session_id,
            &SessionSummarizeRequest {
                prompt: Some("Fix JWT auth refactor".to_string()),
                max_length: Some(32),
                style: Some("kebab-case".to_string()),
            },
        )
        .await?;
    assert_eq!(summary_repeat, summary, "summarize must be deterministic");

    let recording = client
        .download_session_recording(&session_id, Some(&SessionRecordingQuery::default()))
        .await?;
    assert_eq!(recording.format, "ahr-json");
    assert!(
        !recording.events.is_empty(),
        "create_task status event should be replayed from durable AHR recording"
    );
    let recording_response = reqwest::Client::new()
        .get(format!(
            "{}/api/v1/sessions/{session_id}/recording",
            server.base_url
        ))
        .send()
        .await?;
    assert!(recording_response.status().is_success());
    let headers = recording_response.headers().clone();
    assert_eq!(
        headers.get("x-ah-recording-format").and_then(|value| value.to_str().ok()),
        Some("ahr-json")
    );
    assert!(
        headers
            .get(reqwest::header::CONTENT_DISPOSITION)
            .and_then(|value| value.to_str().ok())
            .is_some_and(|value| value.contains(&session_id) && value.contains("attachment")),
        "recording download should carry an attachment filename"
    );
    let recording_body = recording_response.json::<SessionRecordingResponse>().await?;
    assert_eq!(recording_body.format, "ahr-json");
    assert_eq!(
        headers
            .get("x-ah-recording-event-count")
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.parse::<usize>().ok()),
        Some(recording_body.events.len())
    );

    server.stop().await;

    let restarted = create_m12_server(temp.path()).await?;
    let restarted_client = RestClient::from_url(&restarted.base_url, AuthConfig::default())?;
    let restarted_timeline = restarted_client.get_session_timeline(&session_id).await?;
    let restarted_midpoint = restarted_timeline
        .moments
        .iter()
        .find(|moment| moment.id == midpoint_moment_id)
        .expect("timeline moments must survive restart");
    assert_eq!(restarted_midpoint.label, "named midpoint");
    assert_eq!(
        restarted_midpoint.fs_snapshot_id.as_deref(),
        Some(midpoint_snapshot_id.as_str()),
        "event-to-snapshot references must survive restart"
    );
    let restarted_seek = restarted_client
        .seek_session(
            &session_id,
            &SessionSeekRequest {
                moment_id: Some(midpoint_moment_id.clone()),
                mount_readonly: Some(true),
                ..Default::default()
            },
        )
        .await?;
    assert_eq!(
        fs::read_to_string(PathBuf::from(&restarted_seek.mount_path).join("story.txt"))?,
        "base\nmidpoint\n"
    );
    assert_eq!(
        fs::read_to_string(workspace.join("story.txt"))?,
        "base\nmidpoint\nhead\n",
        "restart seek must still not mutate the active workspace"
    );

    restarted.stop().await;
    Ok(())
}

#[tokio::test]
async fn e2e_complete_rest_m12_time_travel_and_branch() -> anyhow::Result<()> {
    let mut log = TestLog::new("e2e-time-travel-branch");
    let temp = tempfile::tempdir()?;
    let workspace = temp.path().join("workspace");
    fs::create_dir_all(&workspace)?;

    let server = create_m12_server(temp.path()).await?;
    let client = RestClient::from_url(&server.base_url, AuthConfig::default())?;
    let (session_id, _base_snapshot_id, midpoint_moment_id, _head_snapshot_id) =
        create_session_with_three_moments(
            &client,
            &workspace,
            "complete REST M12 branch from persisted moment",
        )
        .await?;
    server.stop().await;

    let restarted = create_m12_server(temp.path()).await?;
    let restarted_client = RestClient::from_url(&restarted.base_url, AuthConfig::default())?;
    let timeline = restarted_client.get_session_timeline(&session_id).await?;
    let midpoint_snapshot_id = timeline
        .moments
        .iter()
        .find(|moment| moment.id == midpoint_moment_id)
        .and_then(|moment| moment.fs_snapshot_id.clone())
        .expect("persisted midpoint snapshot");

    let branch = restarted_client
        .branch_session_from_moment(
            &session_id,
            &SessionBranchFromMomentRequest {
                moment_id: Some(midpoint_moment_id.clone()),
                name: Some("m12-midpoint-child".to_string()),
                injected_message: Some("continue from the persisted midpoint".to_string()),
                ..Default::default()
            },
        )
        .await?;
    log.record(format!(
        "parent {session_id} midpoint {midpoint_snapshot_id} child {} branch {}",
        branch.branch.id, branch.branch.branch_id
    ));
    assert_eq!(branch.branch.parent_session_id, session_id);
    assert_eq!(branch.branch.snapshot_id, midpoint_snapshot_id);
    assert_eq!(
        branch.branch.moment_id.as_deref(),
        Some(midpoint_moment_id.as_str())
    );

    let child_workspace = PathBuf::from(&branch.branch.workspace_mount);
    assert_eq!(
        fs::read_to_string(child_workspace.join("story.txt"))?,
        "base\nmidpoint\n"
    );
    assert!(child_workspace.join("midpoint-only.txt").exists());
    assert!(!child_workspace.join("head-only.txt").exists());
    assert_eq!(
        fs::read_to_string(workspace.join("story.txt"))?,
        "base\nmidpoint\nhead\n",
        "branching from a moment must not mutate the running parent branch"
    );

    let branches = restarted_client.list_session_branches(&session_id).await?;
    let branch_summary = branches
        .branches
        .iter()
        .find(|summary| summary.id == branch.branch.id)
        .expect("branch summary");
    assert_eq!(branch_summary.snapshot_id, midpoint_snapshot_id);
    assert_eq!(
        branch_summary.branch_id.as_deref(),
        Some(branch.branch.branch_id.as_str())
    );

    let legacy_branch = restarted_client
        .branch_session(
            &session_id,
            &SessionBranchRequest {
                snapshot_id: None,
                moment_id: Some(midpoint_moment_id),
                name: Some("m12-legacy-compatible-child".to_string()),
                injected_message: None,
                ..SessionBranchRequest::default()
            },
        )
        .await?;
    assert_eq!(legacy_branch.snapshot_id, branch.branch.snapshot_id);

    restarted.stop().await;
    Ok(())
}
