// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use std::{
    collections::HashMap,
    fs::{self, File, metadata},
    io::Write,
    path::{Path, PathBuf},
    time::Duration,
};

use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild};
use ah_rest_api_contract::{
    CreateAgentFsBranchRequest, CreateSnapshotRequest, CreateTaskRequest, EditorChangeKind,
    OutputConfig, RepoConfig, RepoMode, RuntimeConfig, RuntimeType, SandboxRetargetRequest,
    SandboxRetargetStatus,
};
use ah_rest_client::{AuthConfig, RestClient, RestClientError};
use ah_rest_server::{
    Server, ServerConfig, dependencies::DefaultServerDependencies, state::AppState,
};
use reqwest::StatusCode;
use tokio::task::JoinHandle;
use uuid::Uuid;

struct TestLog {
    path: PathBuf,
    file: File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let mut path = std::env::temp_dir();
        path.push(format!("ah-ide-rest-m3-{name}-{}.log", Uuid::new_v4()));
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

struct EnvVarGuard {
    key: &'static str,
    previous: Option<String>,
}

impl EnvVarGuard {
    fn set(key: &'static str, value: impl AsRef<std::ffi::OsStr>) -> Self {
        let previous = std::env::var(key).ok();
        std::env::set_var(key, value);
        Self { key, previous }
    }
}

impl Drop for EnvVarGuard {
    fn drop(&mut self) {
        match self.previous.as_deref() {
            Some(value) => std::env::set_var(self.key, value),
            None => std::env::remove_var(self.key),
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

async fn create_m3_server(temp: &Path) -> anyhow::Result<RunningServer> {
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse()?,
        database_path: temp.join("rest.sqlite").to_string_lossy().to_string(),
        recordings_dir: Some(temp.join("recordings")),
        enable_cors: true,
        ..ServerConfig::default()
    };
    let deps = DefaultServerDependencies::new_read_only(config).await?;
    let (state, abort_handles) = deps.into_state_with_abort_handles();
    assert!(abort_handles.is_empty());
    start_server(state).await
}

fn sample_task_request(workspace: &Path, prompt: &str) -> CreateTaskRequest {
    CreateTaskRequest {
        tenant_id: None,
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
        }],
        llm_provider: None,
        statistics: None,
        delivery: None,
        output: OutputConfig::default(),
        task_executor: None,
        labels: HashMap::new(),
        webhooks: Vec::new(),
        fleet: None,
        from_snapshot: None,
        context_files: None,
        task_context_files: None,
        with_desktop: None,
        allow_desktop_sharing: false,
        parent_session_id: None,
    }
}

fn assert_server_status<T>(result: Result<T, RestClientError>, expected: StatusCode) {
    match result {
        Err(RestClientError::ServerError { status, .. }) => assert_eq!(status, expected),
        Ok(_) => panic!("request unexpectedly succeeded"),
        Err(err) => panic!("unexpected client error: {err:?}"),
    }
}

#[tokio::test]
async fn e2e_rest_sandbox_diff_two_branches() -> anyhow::Result<()> {
    let mut log = TestLog::new("sandbox-diff-two-branches");
    let temp = tempfile::tempdir()?;
    let workspace = temp.path().join("workspace");
    fs::create_dir_all(&workspace)?;
    fs::write(workspace.join("shared.txt"), "base\n")?;
    fs::write(workspace.join("delete-in-b.txt"), "base keep\n")?;

    let server = create_m3_server(temp.path()).await?;
    let client = RestClient::from_url(&server.base_url, AuthConfig::default())?;
    let task = client
        .create_task(&sample_task_request(&workspace, "editor support M3 diff"))
        .await?;
    let session_id = task
        .session_ids
        .first()
        .cloned()
        .ok_or_else(|| anyhow::anyhow!("task did not create a session"))?;
    let base = client
        .create_snapshot(&CreateSnapshotRequest {
            workspace_path: None,
            session_id: Some(session_id.clone()),
            branch_id: None,
            name: Some("base".to_string()),
        })
        .await?;
    let branch_a = client
        .create_agentfs_branch(&CreateAgentFsBranchRequest {
            from_snapshot: base.id.clone(),
            name: Some("branch-a".to_string()),
            session_id: Some(session_id.clone()),
        })
        .await?;
    let branch_b = client
        .create_agentfs_branch(&CreateAgentFsBranchRequest {
            from_snapshot: base.id.clone(),
            name: Some("branch-b".to_string()),
            session_id: Some(session_id.clone()),
        })
        .await?;
    log.record(format!(
        "task {} session {} branch_a {} branch_b {}",
        task.task_id, session_id, branch_a.id, branch_b.id
    ));

    fs::write(workspace.join("shared.txt"), "branch a\n")?;
    fs::write(workspace.join("delete-in-b.txt"), "branch a keeps this\n")?;
    let _ = fs::remove_file(workspace.join("added-in-b.txt"));
    let _branch_a_head = client
        .create_snapshot(&CreateSnapshotRequest {
            workspace_path: None,
            session_id: Some(session_id.clone()),
            branch_id: Some(branch_a.id.clone()),
            name: Some("branch-a-head".to_string()),
        })
        .await?;

    tokio::time::sleep(Duration::from_millis(2)).await;
    fs::write(workspace.join("shared.txt"), "branch b\n")?;
    fs::remove_file(workspace.join("delete-in-b.txt"))?;
    fs::write(workspace.join("added-in-b.txt"), "branch b adds this\n")?;
    let _branch_b_head = client
        .create_snapshot(&CreateSnapshotRequest {
            workspace_path: None,
            session_id: Some(session_id.clone()),
            branch_id: Some(branch_b.id.clone()),
            name: Some("branch-b-head".to_string()),
        })
        .await?;

    let diff = client.sandbox_diff(&task.task_id, &branch_a.id, &branch_b.id).await?;
    assert_eq!(diff.from_branch, branch_a.id);
    assert_eq!(diff.to_branch, branch_b.id);
    assert!(!diff.retargeted);
    assert_eq!(diff.retarget_status, SandboxRetargetStatus::NotRequested);
    assert!(diff.retarget_message.is_none());
    assert!(
        diff.changes.contains(&ah_rest_api_contract::EditorChangeManifestEntry {
            path: "added-in-b.txt".to_string(),
            kind: EditorChangeKind::Added,
        })
    );
    assert!(
        diff.changes.contains(&ah_rest_api_contract::EditorChangeManifestEntry {
            path: "shared.txt".to_string(),
            kind: EditorChangeKind::Modified,
        })
    );
    assert!(
        diff.changes.contains(&ah_rest_api_contract::EditorChangeManifestEntry {
            path: "delete-in-b.txt".to_string(),
            kind: EditorChangeKind::Deleted,
        })
    );

    let retarget = client
        .sandbox_retarget(
            &task.task_id,
            &SandboxRetargetRequest {
                editor_pid: 4242,
                current_branch_id: branch_a.id.clone(),
            },
        )
        .await?;
    assert_eq!(retarget.from_branch, branch_a.id);
    assert_eq!(retarget.to_branch, branch_b.id);
    assert!(!retarget.retargeted);
    assert_eq!(
        retarget.retarget_status,
        SandboxRetargetStatus::ManifestOnly
    );
    assert!(
        retarget
            .retarget_message
            .as_deref()
            .unwrap_or_default()
            .contains("OS-level editor retarget is not implemented")
    );
    assert_eq!(retarget.changes, diff.changes);

    let _enabled = EnvVarGuard::set("AH_ENABLE_LINUX_SANDBOX_RETARGET", "1");
    let _source = EnvVarGuard::set(
        "AH_LINUX_SANDBOX_RETARGET_SOURCE_PATH",
        workspace.as_os_str(),
    );
    let _target = EnvVarGuard::set(
        "AH_LINUX_SANDBOX_RETARGET_TARGET_PATH",
        workspace.as_os_str(),
    );
    let gated_retarget = client
        .sandbox_retarget(
            &task.task_id,
            &SandboxRetargetRequest {
                editor_pid: std::process::id(),
                current_branch_id: branch_a.id.clone(),
            },
        )
        .await?;
    assert_eq!(gated_retarget.from_branch, branch_a.id);
    assert_eq!(gated_retarget.to_branch, branch_b.id);
    assert!(!gated_retarget.retargeted);
    assert_eq!(
        gated_retarget.retarget_status,
        SandboxRetargetStatus::Blocked
    );
    assert!(
        gated_retarget
            .retarget_message
            .as_deref()
            .unwrap_or_default()
            .contains("blocked:")
    );
    assert_eq!(gated_retarget.changes, diff.changes);

    if !cfg!(windows) {
        let _windows_enabled = EnvVarGuard::set("AH_ENABLE_WINDOWS_SANDBOX_RETARGET", "1");
        let _windows_dir = EnvVarGuard::set(
            "AH_WINDOWS_SANDBOX_RETARGET_DEVICE_MAP_DIR",
            r"\??\ah-sandbox-test",
        );
        let _windows_target = EnvVarGuard::set(
            "AH_WINDOWS_SANDBOX_RETARGET_TARGET",
            r"\Device\AgentFS-test\branches\branch-b",
        );
        let windows_gated_retarget = client
            .sandbox_retarget(
                &task.task_id,
                &SandboxRetargetRequest {
                    editor_pid: std::process::id(),
                    current_branch_id: branch_a.id.clone(),
                },
            )
            .await?;
        assert_eq!(windows_gated_retarget.from_branch, branch_a.id);
        assert_eq!(windows_gated_retarget.to_branch, branch_b.id);
        assert!(!windows_gated_retarget.retargeted);
        assert_eq!(
            windows_gated_retarget.retarget_status,
            SandboxRetargetStatus::Blocked
        );
        assert!(
            windows_gated_retarget
                .retarget_message
                .as_deref()
                .unwrap_or_default()
                .contains("Windows per-process device-map retarget is unsupported")
        );
        assert_eq!(windows_gated_retarget.changes, diff.changes);
    }

    assert_server_status(
        client.sandbox_diff(&task.task_id, &branch_a.id, "missing-branch").await,
        StatusCode::NOT_FOUND,
    );
    assert_server_status(
        client.sandbox_diff("missing-task", &branch_a.id, &branch_b.id).await,
        StatusCode::NOT_FOUND,
    );

    server.stop().await;
    Ok(())
}

#[tokio::test]
async fn e2e_rest_stash_round_trip() -> anyhow::Result<()> {
    let mut log = TestLog::new("stash-round-trip");
    let temp = tempfile::tempdir()?;
    let workspace = temp.path().join("workspace");
    fs::create_dir_all(&workspace)?;
    fs::write(workspace.join("notes.txt"), "base\n")?;

    let server = create_m3_server(temp.path()).await?;
    let client = RestClient::from_url(&server.base_url, AuthConfig::default())?;
    let task = client
        .create_task(&sample_task_request(&workspace, "editor support M3 stash"))
        .await?;
    let other_task = client
        .create_task(&sample_task_request(
            &workspace,
            "editor support M3 stash task isolation",
        ))
        .await?;
    log.record(format!("task {}", task.task_id));
    log.record(format!("other task {}", other_task.task_id));

    let bytes = vec![0, 159, 146, 150, b'\n', 255];
    let editor_pid = 42_424;
    let unsafe_path = "../tabs/dirty buffer.rs";
    let stored = client
        .stash_session_buffer(&task.task_id, editor_pid, unsafe_path, bytes.clone())
        .await?;
    assert_eq!(stored.task_id, task.task_id);
    assert_eq!(stored.editor_pid, editor_pid);
    assert_eq!(stored.basename, "dirty_buffer.rs");
    assert_eq!(stored.size_bytes, bytes.len() as u64);
    assert!(stored.stored);

    let document = client
        .read_stashed_session_buffer(&task.task_id, editor_pid, unsafe_path)
        .await?;
    assert_eq!(document.bytes, bytes);
    assert_eq!(document.status, StatusCode::OK);
    assert_eq!(
        document.content_type.as_deref(),
        Some("application/octet-stream")
    );
    assert_eq!(document.task_id.as_deref(), Some(task.task_id.as_str()));
    assert_eq!(document.editor_pid.as_deref(), Some("42424"));
    assert_eq!(document.basename.as_deref(), Some("dirty_buffer.rs"));

    let stored_path = workspace
        .join(".ah")
        .join("stash")
        .join(&task.task_id)
        .join("dirty_buffer.rs")
        .join(format!("{editor_pid}.buf"));
    assert_eq!(fs::read(&stored_path)?, vec![0, 159, 146, 150, b'\n', 255]);
    assert!(!workspace.join(".ah/stash/tabs").exists());
    assert!(!workspace.join(".ah/stash").join(&task.task_id).join("dirty buffer.rs").exists());

    assert_server_status(
        client
            .read_stashed_session_buffer(&task.task_id, editor_pid + 1, unsafe_path)
            .await,
        StatusCode::NOT_FOUND,
    );
    assert_server_status(
        client
            .read_stashed_session_buffer(&other_task.task_id, editor_pid, unsafe_path)
            .await,
        StatusCode::NOT_FOUND,
    );

    server.stop().await;
    Ok(())
}
