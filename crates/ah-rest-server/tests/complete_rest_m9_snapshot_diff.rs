// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use ah_process_output::ReliableOutput;
use std::{
    collections::HashMap,
    fs::{self, File, metadata},
    io::Write,
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};

use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild};
use ah_rest_api_contract::{
    CreateAgentHarborFsBranchRequest, CreateSnapshotRequest, CreateTaskRequest, OutputConfig,
    RepoConfig, RepoMode, RuntimeConfig, RuntimeType, SnapshotDiffFileStat, TaskDiffResponse,
};
use ah_rest_client::{AuthConfig, RestClient};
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
        path.push(format!("ah-rest-m9-{name}-{}.log", Uuid::new_v4()));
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

async fn create_m9_server(temp: &Path) -> anyhow::Result<RunningServer> {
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
        "M9 tests use read-only dependencies and should not start task execution"
    );
    start_server(state).await
}

fn file_stat<'a>(files: &'a [SnapshotDiffFileStat], path: &str) -> &'a SnapshotDiffFileStat {
    files
        .iter()
        .find(|file| file.path == path)
        .unwrap_or_else(|| panic!("missing file stat for {path}: {files:#?}"))
}

fn run_git(workspace: &Path, args: &[&str]) -> anyhow::Result<()> {
    let output = Command::new("git").current_dir(workspace).args(args).reliable_output()?;
    assert!(
        output.status.success(),
        "git {} failed: {}",
        args.join(" "),
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(())
}

async fn create_task_bound_session(
    http: &reqwest::Client,
    base_url: &str,
    task_id: &str,
    workspace: &Path,
    prompt: &str,
) -> anyhow::Result<String> {
    let response: serde_json::Value = http
        .post(format!("{base_url}/api/v1/sessions"))
        .json(&serde_json::json!({
            "task_id": task_id,
            "prompt": prompt,
            "workspace_path": workspace.to_string_lossy().to_string(),
        }))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;

    response["session_id"]
        .as_str()
        .map(ToOwned::to_owned)
        .ok_or_else(|| anyhow::anyhow!("session creation response missing session_id: {response}"))
}

#[tokio::test]
async fn test_snapshot_diff_matches_workspace_delta_cases() -> anyhow::Result<()> {
    let mut log = TestLog::new("snapshot-delta-cases");
    let temp = tempfile::tempdir()?;
    let workspace = temp.path().join("workspace");
    fs::create_dir_all(&workspace)?;
    fs::write(workspace.join("keep.txt"), "unchanged\n")?;
    fs::write(workspace.join("rename-source.txt"), "rename me\n")?;
    fs::write(workspace.join("delete-me.txt"), "delete me\n")?;

    let server = create_m9_server(temp.path()).await?;
    let client = RestClient::from_url(&server.base_url, AuthConfig::default())?;
    let base = client
        .create_snapshot(&CreateSnapshotRequest {
            workspace_path: Some(workspace.to_string_lossy().to_string()),
            session_id: None,
            branch_id: None,
            name: Some("base".to_string()),
        })
        .await?;
    log.record(format!("base snapshot {} {}", base.id, base.content_id));

    let empty = client.diff_snapshots(&base.id, &base.content_id).await?;
    assert_eq!(empty.files_changed, 0);
    assert_eq!(empty.lines_added, 0);
    assert_eq!(empty.lines_removed, 0);
    assert!(empty.files.is_empty());
    assert!(empty.diff.is_empty());

    fs::write(workspace.join("added.txt"), "one\ntwo\n")?;
    fs::rename(
        workspace.join("rename-source.txt"),
        workspace.join("renamed-target.txt"),
    )?;
    fs::remove_file(workspace.join("delete-me.txt"))?;
    fs::write(workspace.join("blob.bin"), [0, 159, 146, 150, 255, 10])?;

    let head = client
        .create_snapshot(&CreateSnapshotRequest {
            workspace_path: Some(workspace.to_string_lossy().to_string()),
            session_id: None,
            branch_id: None,
            name: Some("head".to_string()),
        })
        .await?;
    let diff = client.diff_snapshots(&head.id, &base.id).await?;
    log.record(format!(
        "head snapshot {} {}; files {:?}",
        head.id, head.content_id, diff.files
    ));

    assert_eq!(diff.from.id, base.id);
    assert_eq!(diff.to.id, head.id);
    assert_eq!(diff.files_changed, 4);
    assert_eq!(diff.lines_added, 2);
    assert_eq!(diff.lines_removed, 1);
    assert_eq!(
        diff.files.iter().map(|file| file.path.as_str()).collect::<Vec<_>>(),
        vec![
            "added.txt",
            "blob.bin",
            "delete-me.txt",
            "renamed-target.txt"
        ]
    );

    let added = file_stat(&diff.files, "added.txt");
    assert_eq!(added.status, "added");
    assert_eq!(
        (added.lines_added, added.lines_removed, added.binary),
        (2, 0, false)
    );

    let deleted = file_stat(&diff.files, "delete-me.txt");
    assert_eq!(deleted.status, "deleted");
    assert_eq!(
        (deleted.lines_added, deleted.lines_removed, deleted.binary),
        (0, 1, false)
    );

    let renamed = file_stat(&diff.files, "renamed-target.txt");
    assert_eq!(renamed.status, "renamed");
    assert_eq!(renamed.old_path.as_deref(), Some("rename-source.txt"));
    assert_eq!(
        (renamed.lines_added, renamed.lines_removed, renamed.binary),
        (0, 0, false)
    );

    let binary = file_stat(&diff.files, "blob.bin");
    assert_eq!(binary.status, "added");
    assert!(binary.binary);
    assert_eq!((binary.lines_added, binary.lines_removed), (0, 0));
    assert!(
        diff.diff.contains("Binary files /dev/null and b/blob.bin differ"),
        "binary marker should be normalized and stable: {}",
        diff.diff
    );
    assert!(
        !diff.diff.contains("from/") && !diff.diff.contains("to/"),
        "snapshot diff paths should be normalized: {}",
        diff.diff
    );

    server.stop().await;
    Ok(())
}

#[tokio::test]
async fn test_legacy_task_diff_aggregates_agentharborfs_branch_files_for_task_sessions()
-> anyhow::Result<()> {
    let mut log = TestLog::new("task-diff-agentharborfs-branch-aggregation");
    let temp = tempfile::tempdir()?;
    let workspace = temp.path().join("workspace");
    fs::create_dir_all(workspace.join("src"))?;
    fs::write(workspace.join(".gitkeep"), "base\n")?;

    let server = create_m9_server(temp.path()).await?;
    let client = RestClient::from_url(&server.base_url, AuthConfig::default())?;
    let http = reqwest::Client::new();
    let task = client
        .create_task(&sample_task_request(
            &workspace,
            "complete REST M9 task diff branch aggregation",
        ))
        .await?;
    let m0_session_id = task.session_ids.first().expect("session id").clone();
    let m1_session_id = create_task_bound_session(
        &http,
        &server.base_url,
        &task.task_id,
        &workspace,
        "second milestone session",
    )
    .await?;

    let base = client
        .create_snapshot(&CreateSnapshotRequest {
            workspace_path: None,
            session_id: Some(m0_session_id.clone()),
            branch_id: None,
            name: Some("task-base".to_string()),
        })
        .await?;
    let m0_branch = client
        .create_agentharborfs_branch(&CreateAgentHarborFsBranchRequest {
            from_snapshot: base.id.clone(),
            name: Some("task-m0".to_string()),
            session_id: Some(m0_session_id.clone()),
        })
        .await?;
    fs::write(workspace.join("src/greeting.txt"), "greeting=hello\n")?;
    let m0_head = client
        .create_snapshot(&CreateSnapshotRequest {
            workspace_path: None,
            session_id: Some(m0_session_id.clone()),
            branch_id: Some(m0_branch.id.clone()),
            name: Some("task-m0-head".to_string()),
        })
        .await?;

    fs::remove_file(workspace.join("src/greeting.txt"))?;
    let m1_branch = client
        .create_agentharborfs_branch(&CreateAgentHarborFsBranchRequest {
            from_snapshot: base.id.clone(),
            name: Some("task-m1".to_string()),
            session_id: Some(m1_session_id.clone()),
        })
        .await?;
    fs::write(workspace.join("src/farewell.txt"), "farewell=goodbye\n")?;
    let m1_head = client
        .create_snapshot(&CreateSnapshotRequest {
            workspace_path: None,
            session_id: Some(m1_session_id.clone()),
            branch_id: Some(m1_branch.id.clone()),
            name: Some("task-m1-head".to_string()),
        })
        .await?;

    let diff = client.get_task_diff(&task.task_id).await?;
    log.record(format!(
        "task {} m0 {} {} -> {} m1 {} {} -> {}",
        task.task_id,
        m0_session_id,
        m0_branch.id,
        m0_head.id,
        m1_session_id,
        m1_branch.id,
        m1_head.id
    ));
    assert_eq!(diff.files_changed, 2);
    assert_eq!(diff.lines_added, 2);
    assert_eq!(diff.lines_removed, 0);
    assert!(
        diff.stat.contains("src/greeting.txt"),
        "task diff should include M0 branch file: {diff:#?}"
    );
    assert!(
        diff.stat.contains("src/farewell.txt"),
        "task diff should include M1 branch file: {diff:#?}"
    );
    assert!(
        diff.diff.contains("greeting=hello"),
        "task diff should include M0 branch content: {diff:#?}"
    );
    assert!(
        diff.diff.contains("farewell=goodbye"),
        "task diff should include M1 branch content: {diff:#?}"
    );

    server.stop().await;
    Ok(())
}

#[tokio::test]
async fn test_session_diff_api_uses_snapshot_anchors() -> anyhow::Result<()> {
    let mut log = TestLog::new("session-diff");
    let temp = tempfile::tempdir()?;
    let workspace = temp.path().join("workspace");
    fs::create_dir_all(&workspace)?;
    fs::write(workspace.join("app.txt"), "base\n")?;

    let server = create_m9_server(temp.path()).await?;
    let client = RestClient::from_url(&server.base_url, AuthConfig::default())?;
    let task = client
        .create_task(&sample_task_request(
            &workspace,
            "complete REST M9 session diff",
        ))
        .await?;
    let session_id = task.session_ids.first().expect("session id").clone();
    let base = client
        .create_snapshot(&CreateSnapshotRequest {
            workspace_path: None,
            session_id: Some(session_id.clone()),
            branch_id: None,
            name: Some("session-base".to_string()),
        })
        .await?;
    let branch = client
        .create_agentharborfs_branch(&CreateAgentHarborFsBranchRequest {
            from_snapshot: base.id.clone(),
            name: Some("session-main".to_string()),
            session_id: Some(session_id.clone()),
        })
        .await?;
    fs::write(workspace.join("app.txt"), "base\nsnapshot-head\n")?;
    let head = client
        .create_snapshot(&CreateSnapshotRequest {
            workspace_path: None,
            session_id: Some(session_id.clone()),
            branch_id: Some(branch.id.clone()),
            name: Some("session-head".to_string()),
        })
        .await?;
    fs::write(workspace.join("app.txt"), "LIVE WORKSPACE MUST NOT LEAK\n")?;

    let diff = client.diff_session(&session_id).await?;
    log.record(format!(
        "session {} branch {} base {} head {}",
        session_id, branch.id, base.id, head.id
    ));
    assert_eq!(diff.subject.kind, "session");
    assert_eq!(diff.subject.id, session_id);
    assert_eq!(diff.from.id, base.id);
    assert_eq!(diff.to.id, head.id);
    assert_eq!(diff.files_changed, 1);
    assert_eq!(diff.lines_added, 1);
    assert_eq!(diff.lines_removed, 0);
    assert!(diff.diff.contains("+snapshot-head"));
    assert!(!diff.diff.contains("LIVE WORKSPACE"));
    assert_eq!(file_stat(&diff.files, "app.txt").status, "modified");

    server.stop().await;
    Ok(())
}

#[tokio::test]
async fn test_legacy_task_diff_deprecation_headers() -> anyhow::Result<()> {
    let mut log = TestLog::new("legacy-deprecation");
    let temp = tempfile::tempdir()?;
    let workspace = temp.path().join("workspace");
    fs::create_dir_all(&workspace)?;
    run_git(&workspace, &["init", "--initial-branch", "main"])?;
    run_git(&workspace, &["config", "user.email", "rest-m9@example.com"])?;
    run_git(&workspace, &["config", "user.name", "REST M9"])?;
    fs::write(workspace.join("tracked.txt"), "base\n")?;
    run_git(&workspace, &["add", "tracked.txt"])?;
    run_git(&workspace, &["commit", "-m", "base"])?;
    fs::write(workspace.join("tracked.txt"), "base\nlegacy\n")?;

    let server = create_m9_server(temp.path()).await?;
    let client = RestClient::from_url(&server.base_url, AuthConfig::default())?;
    let task = client
        .create_task(&sample_task_request(
            &workspace,
            "complete REST M9 legacy diff",
        ))
        .await?;
    log.record(format!("task {}", task.task_id));

    let response = reqwest::Client::new()
        .get(format!(
            "{}/api/v1/tasks/{}/diff",
            server.base_url, task.task_id
        ))
        .send()
        .await?;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.headers().get("Deprecation").and_then(|value| value.to_str().ok()),
        Some("true")
    );
    assert!(
        response.headers().get("Sunset").is_some(),
        "legacy task diff should advertise a sunset date"
    );
    assert!(
        response
            .headers()
            .get("Warning")
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default()
            .contains("deprecated")
    );
    let body = response.json::<TaskDiffResponse>().await?;
    assert_eq!(body.task_id, task.task_id);
    assert!(body.diff.contains("+legacy"));

    server.stop().await;
    Ok(())
}
