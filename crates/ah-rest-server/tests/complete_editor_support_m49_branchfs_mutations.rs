// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use std::{
    fs::{self, File, metadata},
    io::Write,
    path::{Path, PathBuf},
    time::Duration,
};

use ah_rest_api_contract::{
    AgentHarborFsManifestEntryKind, BranchFsMoveRequest, BranchFsMutationResponse,
    CreateAgentHarborFsBranchRequest, CreateSnapshotRequest, ProblemDetails,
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
        path.push(format!("ah-rest-m49-{name}-{}.log", Uuid::new_v4()));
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

async fn server_for_temp(temp: &Path) -> anyhow::Result<RunningServer> {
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

fn create_workspace(root: &Path) -> anyhow::Result<PathBuf> {
    let workspace = root.join("workspace");
    fs::create_dir_all(workspace.join("src"))?;
    fs::create_dir_all(workspace.join("docs"))?;
    fs::write(workspace.join("README.md"), b"# m49\n")?;
    fs::write(workspace.join("src/main.rs"), b"fn main() {}\n")?;
    fs::write(workspace.join("docs/guide.txt"), b"guide\n")?;
    Ok(workspace)
}

async fn create_branch_for_workspace(
    client: &RestClient,
    workspace: &Path,
) -> anyhow::Result<(String, String)> {
    let snapshot = client
        .create_snapshot(&CreateSnapshotRequest {
            workspace_path: Some(workspace.to_string_lossy().to_string()),
            session_id: None,
            branch_id: None,
            name: Some("m49-base".to_string()),
        })
        .await?;
    let branch = client
        .create_agentharborfs_branch(&CreateAgentHarborFsBranchRequest {
            from_snapshot: snapshot.id.clone(),
            session_id: None,
            name: Some("m49-branch".to_string()),
        })
        .await?;
    Ok((branch.id, snapshot.id))
}

#[tokio::test]
async fn e2e_branchfs_write_file_round_trip() -> anyhow::Result<()> {
    let mut log = TestLog::new("write-file-round-trip");
    let temp = tempfile::tempdir()?;
    let workspace = create_workspace(temp.path())?;
    let server = server_for_temp(temp.path()).await?;
    let client = RestClient::from_url(&server.base_url, AuthConfig::default())?;
    let (branch_id, _) = create_branch_for_workspace(&client, &workspace).await?;
    let original = client.get_agentharborfs_branch(&branch_id).await?;

    let created = client
        .write_agentharborfs_branch_file(
            &branch_id,
            "src/generated.txt",
            b"first write\n".to_vec(),
            Some(&original.head_snapshot.id),
        )
        .await?;
    assert_ne!(
        created.head.head_snapshot_id, original.head_snapshot.id,
        "write should advance branch head"
    );
    assert_eq!(created.operation, "writeFile");

    let read = client.read_agentharborfs_branch_file(&branch_id, "src/generated.txt").await?;
    assert_eq!(read.bytes, b"first write\n");
    let overwritten = reqwest::Client::new()
        .put(format!(
            "{}/api/v1/branches/{}/files/src/generated.txt",
            server.base_url, branch_id
        ))
        .header("If-Match", format!("\"{}\"", created.head.head_snapshot_id))
        .header("X-AH-Expected-Head", &created.head.head_snapshot_id)
        .body("second write\n")
        .send()
        .await?;
    assert_eq!(overwritten.status(), StatusCode::OK);
    let overwritten = overwritten.json::<BranchFsMutationResponse>().await?;
    assert_ne!(
        overwritten.head.head_snapshot_id,
        created.head.head_snapshot_id
    );
    let read = client.read_agentharborfs_branch_file(&branch_id, "src/generated.txt").await?;
    assert_eq!(read.bytes, b"second write\n");

    let branch = client.get_agentharborfs_branch(&branch_id).await?;
    assert_eq!(branch.head_snapshot.id, overwritten.head.head_snapshot_id);
    assert_eq!(
        branch.head_snapshot.content_id,
        overwritten.head.head_content_id
    );
    let diff = client.diff_agentharborfs_branch(&branch_id).await?;
    assert!(diff.files.iter().any(|file| file.path == "src/generated.txt"));

    log.record(format!(
        "branch {branch_id} advanced {} -> {}",
        original.head_snapshot.id, branch.head_snapshot.id
    ));
    server.stop().await;
    Ok(())
}

#[tokio::test]
async fn e2e_branchfs_conflict_expected_head() -> anyhow::Result<()> {
    let mut log = TestLog::new("conflict-expected-head");
    let temp = tempfile::tempdir()?;
    let workspace = create_workspace(temp.path())?;
    let server = server_for_temp(temp.path()).await?;
    let client = RestClient::from_url(&server.base_url, AuthConfig::default())?;
    let (branch_id, _) = create_branch_for_workspace(&client, &workspace).await?;
    let stale_head = client.get_agentharborfs_branch(&branch_id).await?.head_snapshot.id;

    client
        .write_agentharborfs_branch_file(
            &branch_id,
            "src/race.txt",
            b"client A\n".to_vec(),
            Some(&stale_head),
        )
        .await?;
    let err = client
        .write_agentharborfs_branch_file(
            &branch_id,
            "src/race.txt",
            b"client B\n".to_vec(),
            Some(&stale_head),
        )
        .await
        .expect_err("stale write must fail");
    let RestClientError::ServerError { status, details } = err else {
        panic!("expected structured server error");
    };
    assert_eq!(status, StatusCode::PRECONDITION_FAILED);
    assert_eq!(
        details.errors.get("expectedHead"),
        Some(&vec![stale_head.clone()])
    );
    assert!(details.errors.contains_key("currentHead"));
    assert!(details.errors.contains_key("currentHeadContentId"));

    let read = client.read_agentharborfs_branch_file(&branch_id, "src/race.txt").await?;
    assert_eq!(read.bytes, b"client A\n");

    log.record("stale If-Match returned 412 with current/expected head details");
    server.stop().await;
    Ok(())
}

#[tokio::test]
async fn e2e_branchfs_tree_mutations() -> anyhow::Result<()> {
    let mut log = TestLog::new("tree-mutations");
    let temp = tempfile::tempdir()?;
    let workspace = create_workspace(temp.path())?;
    let server = server_for_temp(temp.path()).await?;
    let client = RestClient::from_url(&server.base_url, AuthConfig::default())?;
    let (branch_id, _) = create_branch_for_workspace(&client, &workspace).await?;
    let mut expected = client.get_agentharborfs_branch(&branch_id).await?.head_snapshot.id;

    let mkdir = client
        .create_agentharborfs_branch_directory(&branch_id, "notes", Some(&expected))
        .await?;
    expected = mkdir.head.head_snapshot_id;
    let write = client
        .write_agentharborfs_branch_file(
            &branch_id,
            "notes/a.txt",
            b"tree mutation\n".to_vec(),
            Some(&expected),
        )
        .await?;
    expected = write.head.head_snapshot_id;
    let move_dir = client
        .move_agentharborfs_branch_path(
            &branch_id,
            &BranchFsMoveRequest {
                from: "notes".to_string(),
                to: "renamed".to_string(),
                overwrite: false,
            },
            Some(&expected),
        )
        .await?;
    expected = move_dir.head.head_snapshot_id;
    let move_file = client
        .move_agentharborfs_branch_path(
            &branch_id,
            &BranchFsMoveRequest {
                from: "renamed/a.txt".to_string(),
                to: "renamed/b.txt".to_string(),
                overwrite: false,
            },
            Some(&expected),
        )
        .await?;
    expected = move_file.head.head_snapshot_id;

    let read = client.read_agentharborfs_branch_file(&branch_id, "renamed/b.txt").await?;
    assert_eq!(read.bytes, b"tree mutation\n");
    let manifest = client.get_agentharborfs_branch_manifest(&branch_id, None).await?;
    assert!(manifest.manifest.entries.iter().any(|entry| {
        entry.path == "renamed" && entry.kind == AgentHarborFsManifestEntryKind::Directory
    }));
    assert!(manifest.manifest.entries.iter().any(|entry| {
        entry.path == "renamed/b.txt" && entry.kind == AgentHarborFsManifestEntryKind::File
    }));
    let changed_diff = client.diff_agentharborfs_branch(&branch_id).await?;
    assert!(
        changed_diff.files.iter().any(|file| file.path == "renamed/b.txt"),
        "diff should expose the branch-created file before deletion"
    );

    let conflict = client
        .create_agentharborfs_branch_directory(&branch_id, "renamed", Some(&expected))
        .await
        .expect_err("creating an existing directory must return 409");
    assert_conflict_and_head_unchanged(&client, &branch_id, &expected, conflict).await?;

    let conflict = client
        .move_agentharborfs_branch_path(
            &branch_id,
            &BranchFsMoveRequest {
                from: "renamed/b.txt".to_string(),
                to: "README.md".to_string(),
                overwrite: false,
            },
            Some(&expected),
        )
        .await
        .expect_err("moving over an existing path without overwrite must return 409");
    assert_conflict_and_head_unchanged(&client, &branch_id, &expected, conflict).await?;

    let conflict = client
        .delete_agentharborfs_branch_path(&branch_id, "renamed", Some(&expected))
        .await
        .expect_err("deleting a non-empty directory must return 409");
    assert_conflict_and_head_unchanged(&client, &branch_id, &expected, conflict).await?;

    let conflict = client
        .move_agentharborfs_branch_path(
            &branch_id,
            &BranchFsMoveRequest {
                from: "renamed/b.txt".to_string(),
                to: "renamed/b.txt".to_string(),
                overwrite: true,
            },
            Some(&expected),
        )
        .await
        .expect_err("moving a path onto itself must return 409");
    assert_conflict_and_head_unchanged(&client, &branch_id, &expected, conflict).await?;

    let delete_file = client
        .delete_agentharborfs_branch_path(&branch_id, "renamed/b.txt", Some(&expected))
        .await?;
    expected = delete_file.head.head_snapshot_id;
    client
        .delete_agentharborfs_branch_path(&branch_id, "renamed", Some(&expected))
        .await?;

    let missing = client.read_agentharborfs_branch_file(&branch_id, "renamed/b.txt").await;
    assert!(
        matches!(missing, Err(RestClientError::ServerError { status, .. }) if status == StatusCode::NOT_FOUND)
    );
    assert!(
        !client
            .get_agentharborfs_branch_manifest(&branch_id, None)
            .await?
            .manifest
            .entries
            .iter()
            .any(|entry| entry.path.starts_with("renamed"))
    );

    log.record("mkdir/write/move/delete tree operations all advanced branch head");
    server.stop().await;
    Ok(())
}

async fn assert_conflict_and_head_unchanged(
    client: &RestClient,
    branch_id: &str,
    expected_head: &str,
    err: RestClientError,
) -> anyhow::Result<()> {
    let RestClientError::ServerError { status, .. } = err else {
        panic!("expected structured server error");
    };
    assert_eq!(status, StatusCode::CONFLICT);
    let branch = client.get_agentharborfs_branch(branch_id).await?;
    assert_eq!(branch.head_snapshot.id, expected_head);
    Ok(())
}

#[tokio::test]
async fn e2e_branchfs_readonly_rejections() -> anyhow::Result<()> {
    let mut log = TestLog::new("readonly-rejections");
    let temp = tempfile::tempdir()?;
    let workspace = create_workspace(temp.path())?;
    let server = server_for_temp(temp.path()).await?;
    let client = RestClient::from_url(&server.base_url, AuthConfig::default())?;
    let (_, snapshot_id) = create_branch_for_workspace(&client, &workspace).await?;
    let before = client.get_agentharborfs_snapshot_manifest(&snapshot_id, None).await?;

    let http = reqwest::Client::new();
    let response = http
        .put(format!(
            "{}/api/v1/snapshots/{}/files/README.md",
            server.base_url, snapshot_id
        ))
        .body("mutate immutable snapshot")
        .send()
        .await?;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    let problem = response.json::<ProblemDetails>().await?;
    assert!(problem.detail.contains("immutable"));

    let response = http
        .post(format!(
            "{}/api/v1/snapshots/{}/directories/new-dir",
            server.base_url, snapshot_id
        ))
        .send()
        .await?;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    let problem = response.json::<ProblemDetails>().await?;
    assert!(problem.detail.contains("immutable"));

    let after = client.get_agentharborfs_snapshot_manifest(&snapshot_id, None).await?;
    assert_eq!(after.manifest.manifest_hash, before.manifest.manifest_hash);
    assert!(after.manifest.entries.iter().any(|entry| {
        entry.path == "README.md" && entry.kind == AgentHarborFsManifestEntryKind::File
    }));

    log.record("snapshot mutation rejected with 403 and content unchanged");
    server.stop().await;
    Ok(())
}
