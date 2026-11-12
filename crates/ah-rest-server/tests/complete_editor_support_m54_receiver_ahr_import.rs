// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Windows: the receiver-side AHR import materialization reads the imported repo
// through the AgentHarborFS import filesystem mount, which is FUSE/FSKit-based. The
// server returns 501 "AgentHarborFS import filesystem mounts are implemented on Linux
// and macOS" because the WinFSP port does not yet cover it, so this suite is
// gated off on Windows.
#![cfg(not(target_os = "windows"))]

use ah_process_output::ReliableOutput;
use std::{
    collections::BTreeMap,
    fs::{self, File, metadata},
    io::Write,
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};

use ah_rest_api_contract::{
    AgentHarborFsImportMaterializationMode, AgentHarborFsManifestEntryKind,
    AgentHarborFsManifestResponse, CreateAgentHarborFsBranchRequest,
    CreateAgentHarborFsImportRequest, CreateSnapshotRequest,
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
        path.push(format!("ah-rest-m54-{name}-{}.log", Uuid::new_v4()));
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

async fn assert_server_offline(base_url: &str) -> anyhow::Result<()> {
    let client = reqwest::Client::builder().timeout(Duration::from_millis(250)).build()?;
    let healthz = format!("{base_url}/api/v1/healthz");
    let response = client.get(&healthz).send().await;
    assert!(
        response.as_ref().map_or(true, |response| !response.status().is_success()),
        "source server should be offline after shutdown, but {healthz} returned {:?}",
        response.as_ref().map(|response| response.status())
    );
    Ok(())
}

fn run_git(workspace: &Path, args: &[&str]) -> anyhow::Result<()> {
    let output = Command::new("git").arg("-C").arg(workspace).args(args).reliable_output()?;
    anyhow::ensure!(
        output.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(())
}

fn run_git_capture(workspace: &Path, args: &[&str], home: &Path) -> anyhow::Result<String> {
    let output = Command::new("git")
        .arg("-c")
        .arg(format!("safe.directory={}", workspace.display()))
        .arg("-C")
        .arg(workspace)
        .args(args)
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", home.join("gitconfig"))
        .env("HOME", home)
        .reliable_output()?;
    anyhow::ensure!(
        output.status.success(),
        "git {:?} failed: stdout={} stderr={}",
        args,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(String::from_utf8_lossy(&output.stdout).to_string())
}

fn init_git_workspace(root: &Path) -> anyhow::Result<PathBuf> {
    let workspace = root.join("workspace");
    fs::create_dir_all(workspace.join("src"))?;
    fs::write(
        workspace.join("src/lib.rs"),
        b"pub fn value() -> &'static str { \"base\" }\n",
    )?;
    fs::write(workspace.join("README.md"), b"# M54\n")?;

    let init = Command::new("git")
        .arg("-C")
        .arg(&workspace)
        .args(["init", "-b", "main"])
        .reliable_output()?;
    if !init.status.success() {
        run_git(&workspace, &["init"])?;
        run_git(&workspace, &["checkout", "-b", "main"])?;
    }
    run_git(&workspace, &["config", "user.name", "Agent Harbor"])?;
    run_git(
        &workspace,
        &["config", "user.email", "agent-harbor@example.test"],
    )?;
    run_git(&workspace, &["add", "src/lib.rs", "README.md"])?;
    run_git(&workspace, &["commit", "-m", "base"])?;

    fs::write(
        workspace.join("src/lib.rs"),
        b"pub fn value() -> &'static str { \"receiver full ahr\" }\n",
    )?;
    fs::write(workspace.join("notes.md"), b"untracked editor context\n")?;
    Ok(workspace)
}

fn assert_git_metadata_manifest(manifest: &AgentHarborFsManifestResponse) {
    assert!(
        manifest
            .entries
            .iter()
            .any(|entry| entry.path == ".git/HEAD"
                && entry.kind == AgentHarborFsManifestEntryKind::File),
        "manifest must include .git/HEAD"
    );
    assert!(
        manifest.entries.iter().any(|entry| {
            entry.kind == AgentHarborFsManifestEntryKind::File
                && entry.path.starts_with(".git/objects/")
        }),
        "manifest must include .git object files for native git history"
    );
}

fn manifest_blob_sizes(manifest: &AgentHarborFsManifestResponse) -> BTreeMap<String, u64> {
    let mut expected = BTreeMap::new();
    for entry in manifest
        .entries
        .iter()
        .filter(|entry| entry.kind != AgentHarborFsManifestEntryKind::Directory)
    {
        if let Some(previous) = expected.insert(entry.hash.clone(), entry.size) {
            assert_eq!(
                previous, entry.size,
                "duplicate manifest hash {} should have a stable size",
                entry.hash
            );
        }
    }
    expected
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_agentharborfs_import_full_ahr_materialization() -> anyhow::Result<()> {
    if !ah_rest_server::agentharborfs_snapshots::agentharborfs_import_mounts_available() {
        ci_skip_tracker::skip!(
            "AgentHarborFS AHR import mount tests require loaded macFUSE on macOS"
        );
    }

    let mut log = TestLog::new("receiver-full-ahr");
    let temp = tempfile::tempdir()?;
    let source_server = server_for_temp(&temp.path().join("source")).await?;
    let receiver_server = server_for_temp(&temp.path().join("receiver")).await?;
    let source_base_url = source_server.base_url.clone();
    let source_client = RestClient::from_url(&source_base_url, AuthConfig::default())?;
    let receiver_client = RestClient::from_url(&receiver_server.base_url, AuthConfig::default())?;

    let workspace = init_git_workspace(temp.path())?;
    let snapshot = source_client
        .create_snapshot(&CreateSnapshotRequest {
            workspace_path: Some(workspace.to_string_lossy().to_string()),
            session_id: Some("m54-receiver-full-ahr".to_string()),
            branch_id: None,
            name: Some("m54-dirty-head".to_string()),
        })
        .await?;
    let branch = source_client
        .create_agentharborfs_branch(&CreateAgentHarborFsBranchRequest {
            from_snapshot: snapshot.id,
            session_id: Some("m54-receiver-full-ahr".to_string()),
            name: Some("m54-native-git".to_string()),
        })
        .await?;
    let manifest = source_client
        .get_agentharborfs_branch_manifest(&branch.id, None)
        .await?
        .manifest;
    assert_git_metadata_manifest(&manifest);
    let expected_blobs = manifest_blob_sizes(&manifest);
    let import_url = format!(
        "agent-harbor://fs/branch/{}?host={}",
        branch.id,
        urlencoding::encode(&source_base_url)
    );

    let imported = receiver_client
        .create_agentharborfs_import(&CreateAgentHarborFsImportRequest {
            url: import_url.clone(),
            token: None,
            materialization_mode: Some(AgentHarborFsImportMaterializationMode::FullAhr),
        })
        .await?;
    assert_eq!(imported.branch_id, branch.id);
    assert_eq!(imported.source_url, import_url);

    source_server.stop().await;
    assert_server_offline(&source_base_url).await?;

    let mount_path = PathBuf::from(&imported.mount_path);
    assert_eq!(
        fs::read(mount_path.join("src/lib.rs"))?,
        b"pub fn value() -> &'static str { \"receiver full ahr\" }\n"
    );
    assert!(mount_path.join(".git/HEAD").is_file());
    assert!(mount_path.join(".git/index").is_file());

    let git_home = temp.path().join("git-home");
    fs::create_dir_all(&git_home)?;
    let log_output = run_git_capture(
        &mount_path,
        &["log", "--oneline", "--", "src/lib.rs"],
        &git_home,
    )?;
    assert!(
        log_output.contains("base"),
        "imported local path should expose git history, got {log_output:?}"
    );
    let status_output = run_git_capture(
        &mount_path,
        &["status", "--porcelain=v1", "--untracked-files=all"],
        &git_home,
    )?;
    assert!(
        status_output.lines().any(|line| line == " M src/lib.rs"),
        "git status should report the dirty tracked file, got {status_output:?}"
    );
    assert!(
        status_output.lines().any(|line| line == "?? notes.md"),
        "git status should report the untracked file, got {status_output:?}"
    );

    let status = receiver_client.get_agentharborfs_branch_status(&imported.branch_id).await?;
    assert_eq!(status.fetch.state, "complete");
    assert_eq!(status.fetch.blobs_fetched, status.fetch.blobs_total);
    assert_eq!(status.materialization.state, "complete");
    let evidence = status.import.expect("full-AHR import evidence");
    assert_eq!(evidence.source_blob_requests, 0);
    assert_eq!(evidence.errors, Vec::new());
    assert_eq!(evidence.snapshot_index_entries, expected_blobs.len());
    assert_eq!(
        evidence.snapshot_index_blob_reads,
        expected_blobs.len() as u64
    );
    assert!(
        evidence.local_blob_hits > 0,
        "offline full-AHR import should serve reads from receiver-local carried blobs"
    );

    log.record(format!(
        "M54 imported {} blobs for branch {} at {}; git log/status succeeded after source shutdown",
        expected_blobs.len(),
        imported.branch_id,
        mount_path.display()
    ));
    receiver_client.delete_agentharborfs_import(&imported.import_id).await?;
    receiver_server.stop().await;
    Ok(())
}
