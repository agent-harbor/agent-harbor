// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Windows: this test exercises the AgentHarborFS import filesystem mount, which is
// FUSE/FSKit-based. The server returns 501 "AgentHarborFS import filesystem mounts are
// implemented on Linux and macOS" because the WinFSP port does not yet cover it,
// so this suite is gated off on Windows.
#![cfg(not(target_os = "windows"))]

use std::{
    fs::{self, File, metadata},
    io::Write,
    path::{Path, PathBuf},
    time::Duration,
};

use ah_rest_api_contract::{
    CreateAgentHarborFsBranchRequest, CreateAgentHarborFsImportRequest,
    CreateAgentHarborFsShareRequest, CreateSnapshotRequest, ProblemDetails,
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
        path.push(format!("ah-rest-m49-remote-{name}-{}.log", Uuid::new_v4()));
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

async fn server_for_temp(temp: &Path, name: &str) -> anyhow::Result<RunningServer> {
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse()?,
        database_path: temp.join(format!("{name}.sqlite")).to_string_lossy().to_string(),
        recordings_dir: Some(temp.join(format!("{name}-recordings"))),
        enable_cors: true,
        ..ServerConfig::default()
    };
    let deps = DefaultServerDependencies::new_read_only(config).await?;
    let (state, abort_handles) = deps.into_state_with_abort_handles();
    assert!(abort_handles.is_empty());
    start_server(state).await
}

async fn create_source_branch(client: &RestClient, workspace: &Path) -> anyhow::Result<String> {
    let snapshot = client
        .create_snapshot(&CreateSnapshotRequest {
            workspace_path: Some(workspace.to_string_lossy().to_string()),
            session_id: None,
            branch_id: None,
            name: Some("m49-remote-base".to_string()),
        })
        .await?;
    let branch = client
        .create_agentharborfs_branch(&CreateAgentHarborFsBranchRequest {
            from_snapshot: snapshot.id,
            session_id: None,
            name: Some("m49-remote-branch".to_string()),
        })
        .await?;
    Ok(branch.id)
}

#[tokio::test]
async fn e2e_branchfs_remote_write_capability() -> anyhow::Result<()> {
    if !ah_rest_server::agentharborfs_snapshots::agentharborfs_import_mounts_available() {
        ci_skip_tracker::skip!(
            "AgentHarborFS remote branch import tests require loaded macFUSE on macOS"
        );
    }

    let mut log = TestLog::new("readonly-import-limitation");
    let temp = tempfile::tempdir()?;
    let workspace = temp.path().join("source-workspace");
    fs::create_dir_all(&workspace)?;
    fs::write(workspace.join("remote.txt"), b"remote source\n")?;

    let source_server = server_for_temp(temp.path(), "source").await?;
    let import_server = server_for_temp(temp.path(), "import").await?;
    let source_client = RestClient::from_url(&source_server.base_url, AuthConfig::default())?;
    let import_client = RestClient::from_url(&import_server.base_url, AuthConfig::default())?;
    let source_branch_id = create_source_branch(&source_client, &workspace).await?;
    let share = source_client
        .create_agentharborfs_share(&CreateAgentHarborFsShareRequest {
            identifier: source_branch_id.clone(),
            scope: "branch".to_string(),
            ttl: "5m".to_string(),
        })
        .await?;
    let imported = import_client
        .create_agentharborfs_import(&CreateAgentHarborFsImportRequest {
            url: share.url.clone(),
            token: None,
            materialization_mode: None,
        })
        .await?;

    let status = import_client.get_agentharborfs_branch_status(&imported.branch_id).await?;
    assert!(!status.writable);
    assert_eq!(status.mutation_mode, "read-only-import");
    assert_eq!(status.source, "import");

    let response = reqwest::Client::new()
        .put(format!(
            "{}/api/v1/branches/{}/files/remote.txt",
            import_server.base_url, imported.branch_id
        ))
        .header("If-Match", format!("\"{}\"", status.head_snapshot_id))
        .body("attempted remote write\n")
        .send()
        .await?;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    let problem = response.json::<ProblemDetails>().await?;
    assert!(problem.detail.contains("read-only imported branch"));

    let source_file = source_client
        .read_agentharborfs_branch_file(&source_branch_id, "remote.txt")
        .await?;
    assert_eq!(source_file.bytes, b"remote source\n");

    log.record(format!(
        "imported branch {} is explicitly read-only; source branch {} unchanged",
        imported.branch_id, source_branch_id
    ));
    import_server.stop().await;
    source_server.stop().await;
    Ok(())
}
