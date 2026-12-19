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
    CreateAgentHarborFsBranchRequest, CreateSnapshotRequest, CreateTaskRequest, OutputConfig,
    RepoConfig, RepoMode, RuntimeConfig, RuntimeType,
};
use ah_rest_client::{AuthConfig, RestClient};
use ah_rest_server::{
    Server, ServerConfig, dependencies::DefaultServerDependencies, state::AppState,
};
use reqwest::{StatusCode, header};
use tokio::task::JoinHandle;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
};
use uuid::Uuid;

struct TestLog {
    path: PathBuf,
    file: File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let mut path = std::env::temp_dir();
        path.push(format!("ah-rest-m8-{name}-{}.log", Uuid::new_v4()));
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

async fn raw_http_get_status(base_url: &str, path: &str) -> anyhow::Result<StatusCode> {
    let authority = base_url
        .strip_prefix("http://")
        .ok_or_else(|| anyhow::anyhow!("test server URL is not http: {base_url}"))?;
    let mut stream = TcpStream::connect(authority).await?;
    let request = format!("GET {path} HTTP/1.1\r\nHost: {authority}\r\nConnection: close\r\n\r\n");
    stream.write_all(request.as_bytes()).await?;

    let mut response = Vec::new();
    stream.read_to_end(&mut response).await?;
    let response = String::from_utf8_lossy(&response);
    let status = response
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .ok_or_else(|| anyhow::anyhow!("raw response did not include a status line"))?
        .parse::<u16>()?;

    Ok(StatusCode::from_u16(status)?)
}

fn branch_file_path(branch_id: &str, raw_path: &str) -> String {
    format!("/api/v1/branches/{branch_id}/files/{raw_path}")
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

async fn create_session_for_workspace(
    client: &RestClient,
    workspace: &Path,
    prompt: &str,
) -> anyhow::Result<String> {
    let task = client.create_task(&sample_task_request(workspace, prompt)).await?;
    task.session_ids
        .first()
        .cloned()
        .ok_or_else(|| anyhow::anyhow!("task did not create a session"))
}

#[tokio::test]
async fn test_agentharborfs_branch_file_read_path_safety() -> anyhow::Result<()> {
    let mut log = TestLog::new("branch-file-safety");
    let temp = tempfile::tempdir()?;
    let workspace = temp.path().join("workspace");
    fs::create_dir_all(&workspace)?;
    fs::write(workspace.join("notes.txt"), "0123456789\nhello\n")?;
    fs::write(workspace.join("blob.bin"), [0, 159, 146, 150, 255, 10])?;

    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse()?,
        database_path: temp.path().join("rest.sqlite").to_string_lossy().to_string(),
        recordings_dir: Some(temp.path().join("recordings")),
        enable_cors: true,
        ..ServerConfig::default()
    };
    let deps = DefaultServerDependencies::new_read_only(config).await?;
    let (state, abort_handles) = deps.into_state_with_abort_handles();
    assert!(abort_handles.is_empty());

    let server = start_server(state).await?;
    let client = RestClient::from_url(&server.base_url, AuthConfig::default())?;
    let session_id =
        create_session_for_workspace(&client, &workspace, "complete REST M8 file safety").await?;
    let base = client
        .create_snapshot(&CreateSnapshotRequest {
            workspace_path: None,
            session_id: Some(session_id.clone()),
            branch_id: None,
            name: Some("m8-base".to_string()),
        })
        .await?;
    let branch = client
        .create_agentharborfs_branch(&CreateAgentHarborFsBranchRequest {
            from_snapshot: base.id.clone(),
            name: Some("preview".to_string()),
            session_id: Some(session_id),
        })
        .await?;
    log.record(format!("branch {} base {}", branch.id, base.id));

    let http = reqwest::Client::new();
    let text_response = http
        .get(format!(
            "{}/api/v1/branches/{}/files/notes.txt",
            server.base_url, branch.id
        ))
        .send()
        .await?;
    assert_eq!(text_response.status(), StatusCode::OK);
    assert_eq!(
        text_response.headers().get(header::ACCEPT_RANGES).unwrap(),
        "bytes"
    );
    assert_eq!(
        text_response.headers().get(header::CONTENT_LENGTH).unwrap(),
        "17"
    );
    assert!(
        text_response
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default()
            .starts_with("text/plain")
    );
    assert_eq!(
        text_response.bytes().await?.as_ref(),
        b"0123456789\nhello\n"
    );

    let range_response = http
        .get(format!(
            "{}/api/v1/branches/{}/files/notes.txt",
            server.base_url, branch.id
        ))
        .header(header::RANGE, "bytes=2-5")
        .send()
        .await?;
    assert_eq!(range_response.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(
        range_response.headers().get(header::CONTENT_RANGE).unwrap(),
        "bytes 2-5/17"
    );
    assert_eq!(
        range_response.headers().get(header::CONTENT_LENGTH).unwrap(),
        "4"
    );
    assert_eq!(range_response.bytes().await?.as_ref(), b"2345");

    let binary_response = http
        .get(format!(
            "{}/api/v1/branches/{}/files/blob.bin",
            server.base_url, branch.id
        ))
        .send()
        .await?;
    assert_eq!(binary_response.status(), StatusCode::OK);
    assert_eq!(
        binary_response
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok()),
        Some("application/octet-stream")
    );
    assert_eq!(
        binary_response.bytes().await?.as_ref(),
        &[0, 159, 146, 150, 255, 10]
    );

    let suffix_response = http
        .get(format!(
            "{}/api/v1/branches/{}/files/blob.bin",
            server.base_url, branch.id
        ))
        .header(header::RANGE, "bytes=-2")
        .send()
        .await?;
    assert_eq!(suffix_response.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(
        suffix_response.headers().get(header::CONTENT_RANGE).unwrap(),
        "bytes 4-5/6"
    );
    assert_eq!(suffix_response.bytes().await?.as_ref(), &[255, 10]);

    let unsatisfiable = http
        .get(format!(
            "{}/api/v1/branches/{}/files/blob.bin",
            server.base_url, branch.id
        ))
        .header(header::RANGE, "bytes=99-100")
        .send()
        .await?;
    assert_eq!(unsatisfiable.status(), StatusCode::RANGE_NOT_SATISFIABLE);
    assert_eq!(
        unsatisfiable.headers().get(header::CONTENT_RANGE).unwrap(),
        "bytes */6"
    );

    for unsafe_path in ["%2e%2e/notes.txt", "%2Fetc%2Fpasswd", "dir%5Cnotes.txt"] {
        let status =
            raw_http_get_status(&server.base_url, &branch_file_path(&branch.id, unsafe_path))
                .await?;
        assert_eq!(
            status,
            StatusCode::BAD_REQUEST,
            "unsafe path {unsafe_path} should be rejected"
        );
    }

    server.stop().await;
    Ok(())
}

#[tokio::test]
async fn e2e_complete_rest_m8_branch_divergence() -> anyhow::Result<()> {
    let mut log = TestLog::new("branch-divergence");
    let temp = tempfile::tempdir()?;
    let workspace = temp.path().join("workspace");
    fs::create_dir_all(&workspace)?;
    fs::write(workspace.join("app.txt"), "base\n")?;

    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse()?,
        database_path: temp.path().join("rest.sqlite").to_string_lossy().to_string(),
        recordings_dir: Some(temp.path().join("recordings")),
        enable_cors: true,
        ..ServerConfig::default()
    };
    let deps = DefaultServerDependencies::new_read_only(config.clone()).await?;
    let (state, abort_handles) = deps.into_state_with_abort_handles();
    assert!(abort_handles.is_empty());

    let server = start_server(state).await?;
    let client = RestClient::from_url(&server.base_url, AuthConfig::default())?;
    let session_id =
        create_session_for_workspace(&client, &workspace, "complete REST M8 divergence").await?;
    let base = client
        .create_snapshot(&CreateSnapshotRequest {
            workspace_path: None,
            session_id: Some(session_id.clone()),
            branch_id: None,
            name: Some("base".to_string()),
        })
        .await?;
    let branch_a = client
        .create_agentharborfs_branch(&CreateAgentHarborFsBranchRequest {
            from_snapshot: base.content_id.clone(),
            name: Some("branch-a".to_string()),
            session_id: Some(session_id.clone()),
        })
        .await?;
    let branch_b = client
        .create_agentharborfs_branch(&CreateAgentHarborFsBranchRequest {
            from_snapshot: base.id.clone(),
            name: Some("branch-b".to_string()),
            session_id: Some(session_id.clone()),
        })
        .await?;
    log.record(format!(
        "base {} branch_a {} branch_b {}",
        base.id, branch_a.id, branch_b.id
    ));

    fs::write(workspace.join("app.txt"), "base\nbranch-a\n")?;
    let branch_a_head = client
        .create_snapshot(&CreateSnapshotRequest {
            workspace_path: None,
            session_id: Some(session_id.clone()),
            branch_id: Some(branch_a.id.clone()),
            name: Some("branch-a-head".to_string()),
        })
        .await?;
    fs::write(workspace.join("app.txt"), "base\nbranch-b\n")?;
    let branch_b_head = client
        .create_snapshot(&CreateSnapshotRequest {
            workspace_path: None,
            session_id: Some(session_id.clone()),
            branch_id: Some(branch_b.id.clone()),
            name: Some("branch-b-head".to_string()),
        })
        .await?;
    assert_ne!(branch_a_head.id, branch_b_head.id);
    assert_ne!(branch_a_head.content_id, branch_b_head.content_id);

    fs::write(workspace.join("app.txt"), "LIVE WORKSPACE MUST NOT LEAK\n")?;

    let branch_a_after_head = client.get_agentharborfs_branch(&branch_a.id).await?;
    let branch_b_after_head = client.get_agentharborfs_branch(&branch_b.id).await?;
    assert_eq!(branch_a_after_head.base_snapshot.id, base.id);
    assert_eq!(branch_b_after_head.base_snapshot.id, base.id);
    assert_eq!(branch_a_after_head.head_snapshot.id, branch_a_head.id);
    assert_eq!(branch_b_after_head.head_snapshot.id, branch_b_head.id);
    assert_ne!(
        branch_a_after_head.head_snapshot.id,
        branch_b_after_head.head_snapshot.id
    );

    let branch_a_file = client.read_agentharborfs_branch_file(&branch_a.id, "app.txt").await?;
    let branch_b_file = client.read_agentharborfs_branch_file(&branch_b.id, "app.txt").await?;
    assert_eq!(branch_a_file.bytes, b"base\nbranch-a\n");
    assert_eq!(branch_b_file.bytes, b"base\nbranch-b\n");
    assert_eq!(
        fs::read_to_string(workspace.join("app.txt"))?,
        "LIVE WORKSPACE MUST NOT LEAK\n"
    );

    let branch_a_diff = client.diff_agentharborfs_branch(&branch_a.id).await?;
    let branch_b_diff = client.diff_agentharborfs_branch(&branch_b.id).await?;
    assert_eq!(branch_a_diff.subject.id, branch_a.id);
    assert_eq!(branch_a_diff.from.id, base.id);
    assert_eq!(branch_a_diff.to.id, branch_a_head.id);
    assert!(branch_a_diff.diff.contains("+branch-a"));
    assert!(!branch_a_diff.diff.contains("LIVE WORKSPACE"));
    assert_eq!(branch_b_diff.subject.id, branch_b.id);
    assert_eq!(branch_b_diff.from.id, base.id);
    assert_eq!(branch_b_diff.to.id, branch_b_head.id);
    assert!(branch_b_diff.diff.contains("+branch-b"));
    assert!(!branch_b_diff.diff.contains("+branch-a"));

    let listed = client
        .list_agentharborfs_branches(Some(
            &ah_rest_api_contract::ListAgentHarborFsBranchesQuery {
                workspace_path: Some(workspace.to_string_lossy().to_string()),
                session_id: Some(session_id),
            },
        ))
        .await?;
    assert_eq!(listed.branches.len(), 2);

    server.stop().await;

    let restarted_deps = DefaultServerDependencies::new_read_only(config).await?;
    let (restarted_state, restarted_abort_handles) = restarted_deps.into_state_with_abort_handles();
    assert!(restarted_abort_handles.is_empty());
    let restarted = start_server(restarted_state).await?;
    let restarted_client = RestClient::from_url(&restarted.base_url, AuthConfig::default())?;

    let restarted_a = restarted_client.get_agentharborfs_branch(&branch_a.id).await?;
    let restarted_b = restarted_client.get_agentharborfs_branch(&branch_b.id).await?;
    assert_eq!(restarted_a.head_snapshot.id, branch_a_head.id);
    assert_eq!(restarted_b.head_snapshot.id, branch_b_head.id);
    assert_eq!(
        restarted_client
            .read_agentharborfs_branch_file(&branch_a.id, "app.txt")
            .await?
            .bytes,
        b"base\nbranch-a\n"
    );
    assert_eq!(
        restarted_client
            .read_agentharborfs_branch_file(&branch_b.id, "app.txt")
            .await?
            .bytes,
        b"base\nbranch-b\n"
    );
    assert!(
        restarted_client
            .diff_agentharborfs_branch(&branch_a.id)
            .await?
            .diff
            .contains("+branch-a")
    );

    let deleted = restarted_client.delete_agentharborfs_branch(&branch_a.id).await?;
    assert_eq!(deleted.id, branch_a.id);
    assert!(deleted.deleted);
    assert!(restarted_client.get_agentharborfs_branch(&branch_a.id).await.is_err());

    let deleted_file = reqwest::Client::new()
        .get(format!(
            "{}/api/v1/branches/{}/files/app.txt",
            restarted.base_url, branch_a.id
        ))
        .send()
        .await?;
    assert_eq!(deleted_file.status(), StatusCode::NOT_FOUND);
    let remaining = restarted_client.list_agentharborfs_branches(None).await?;
    assert_eq!(remaining.branches.len(), 1);
    assert_eq!(remaining.branches[0].id, branch_b.id);

    restarted.stop().await;
    Ok(())
}
