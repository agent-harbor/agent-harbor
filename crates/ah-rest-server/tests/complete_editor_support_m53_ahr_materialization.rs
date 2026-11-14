// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Windows: AHR export/import materialization reads the imported repo through the
// AgentHarborFS import filesystem mount, which is FUSE/FSKit-based. The server returns
// 501 "AgentHarborFS import filesystem mounts are implemented on Linux and macOS"
// because the WinFSP port does not yet cover it, so this suite is gated off on
// Windows.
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

use ah_recorder::{AhrSnapshotPayloadReader, SnapshotBlobPayload};
use ah_rest_api_contract::{
    AgentHarborFsAhrExportQuery, AgentHarborFsAhrIncludeSnapshot, AgentHarborFsManifestEntry,
    AgentHarborFsManifestEntryKind, AgentHarborFsManifestResponse,
    CreateAgentHarborFsBranchRequest, CreateSnapshotRequest,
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
        path.push(format!("ah-rest-m53-{name}-{}.log", Uuid::new_v4()));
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
    fs::write(workspace.join("README.md"), b"# M53\n")?;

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
        b"pub fn value() -> &'static str { \"dirty native git\" }\n",
    )?;
    fs::write(workspace.join("notes.md"), b"untracked editor context\n")?;
    Ok(workspace)
}

fn manifest_entry<'a>(
    manifest: &'a AgentHarborFsManifestResponse,
    path: &str,
) -> &'a AgentHarborFsManifestEntry {
    manifest
        .entries
        .iter()
        .find(|entry| entry.path == path)
        .unwrap_or_else(|| panic!("manifest should contain {path}"))
}

fn assert_git_metadata_manifest(manifest: &AgentHarborFsManifestResponse) {
    assert_eq!(
        manifest_entry(manifest, ".git/HEAD").kind,
        AgentHarborFsManifestEntryKind::File
    );
    assert_eq!(
        manifest_entry(manifest, ".git/index").kind,
        AgentHarborFsManifestEntryKind::File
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

fn assert_payload_carries_all_manifest_blobs(
    manifest: &AgentHarborFsManifestResponse,
    blobs: &BTreeMap<String, SnapshotBlobPayload>,
) {
    let expected = manifest_blob_sizes(manifest);
    assert_eq!(
        blobs.len(),
        expected.len(),
        "full AHR must carry one blob for every unique non-directory manifest hash"
    );
    for (hash, expected_size) in expected {
        let blob = blobs
            .get(&hash)
            .unwrap_or_else(|| panic!("full AHR should carry manifest blob {hash}"));
        assert_eq!(blob.algorithm, "b3");
        assert_eq!(
            blob.bytes.len() as u64,
            expected_size,
            "full AHR blob {hash} should match manifest size"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_ahr_export_import_materializes_native_git_repo() -> anyhow::Result<()> {
    if !ah_rest_server::agentharborfs_snapshots::agentharborfs_import_mounts_available() {
        ci_skip_tracker::skip!(
            "AgentHarborFS AHR import mount tests require loaded macFUSE on macOS"
        );
    }

    let mut log = TestLog::new("native-git");
    let temp = tempfile::tempdir()?;
    let source_server = server_for_temp(&temp.path().join("source")).await?;
    let receiver_server = server_for_temp(&temp.path().join("receiver")).await?;
    let source_client = RestClient::from_url(&source_server.base_url, AuthConfig::default())?;
    let receiver_client = RestClient::from_url(&receiver_server.base_url, AuthConfig::default())?;

    let workspace = init_git_workspace(temp.path())?;
    let snapshot = source_client
        .create_snapshot(&CreateSnapshotRequest {
            workspace_path: Some(workspace.to_string_lossy().to_string()),
            session_id: Some("m53-native-git".to_string()),
            branch_id: None,
            name: Some("m53-dirty-head".to_string()),
        })
        .await?;
    let branch = source_client
        .create_agentharborfs_branch(&CreateAgentHarborFsBranchRequest {
            from_snapshot: snapshot.id.clone(),
            session_id: Some("m53-native-git".to_string()),
            name: Some("m53-native-git".to_string()),
        })
        .await?;
    let manifest = source_client
        .get_agentharborfs_branch_manifest(&branch.id, None)
        .await?
        .manifest;
    assert_git_metadata_manifest(&manifest);
    let expected_branch_blobs = manifest_blob_sizes(&manifest);
    let expected_branch_bytes: u64 = expected_branch_blobs.values().copied().sum();

    let full_query = AgentHarborFsAhrExportQuery {
        include_snapshot: Some(AgentHarborFsAhrIncludeSnapshot::Full),
        token: None,
    };
    let slim_query = AgentHarborFsAhrExportQuery {
        include_snapshot: Some(AgentHarborFsAhrIncludeSnapshot::Slim),
        token: None,
    };
    let slim_err = source_client
        .download_agentharborfs_branch_ahr(&branch.id, Some(&slim_query))
        .await
        .expect_err("daemon should reject unsupported slim REST AHR export honestly");
    match slim_err {
        RestClientError::ServerError { status, details } => {
            assert_eq!(status, StatusCode::NOT_IMPLEMENTED);
            assert!(
                details.detail.contains("includeSnapshot=slim"),
                "slim rejection should identify the unsupported mode: {:?}",
                details.detail
            );
        }
        other => panic!("unexpected slim AHR export error: {other:?}"),
    }

    let branch_ahr = source_client
        .download_agentharborfs_branch_ahr(&branch.id, Some(&full_query))
        .await?;
    assert_eq!(
        branch_ahr.content_type.as_deref(),
        Some("application/vnd.ah.ahr")
    );
    assert_eq!(
        branch_ahr.content_length,
        Some(branch_ahr.bytes.len() as u64)
    );
    assert_eq!(branch_ahr.source_kind.as_deref(), Some("branch"));
    assert_eq!(branch_ahr.source_id.as_deref(), Some(branch.id.as_str()));
    assert_eq!(
        branch_ahr.snapshot_id.as_deref(),
        Some(snapshot.id.as_str())
    );
    assert_eq!(
        branch_ahr.manifest_hash.as_deref(),
        Some(manifest.manifest_hash.as_str())
    );
    assert_eq!(branch_ahr.include_snapshot.as_deref(), Some("full"));
    assert_eq!(branch_ahr.carried_blobs, Some(expected_branch_blobs.len()));
    assert_eq!(branch_ahr.carried_bytes, Some(expected_branch_bytes));

    let snapshot_manifest = source_client
        .get_agentharborfs_snapshot_manifest(&snapshot.id, None)
        .await?
        .manifest;
    let expected_snapshot_blobs = manifest_blob_sizes(&snapshot_manifest);
    let expected_snapshot_bytes: u64 = expected_snapshot_blobs.values().copied().sum();
    let snapshot_ahr = source_client
        .download_agentharborfs_snapshot_ahr(&snapshot.id, Some(&full_query))
        .await?;
    assert_eq!(snapshot_ahr.source_kind.as_deref(), Some("snapshot"));
    assert_eq!(
        snapshot_ahr.source_id.as_deref(),
        Some(snapshot.id.as_str())
    );
    assert_eq!(
        snapshot_ahr.snapshot_id.as_deref(),
        Some(snapshot.id.as_str())
    );
    assert_eq!(
        snapshot_ahr.manifest_hash.as_deref(),
        Some(snapshot_manifest.manifest_hash.as_str())
    );
    assert_eq!(snapshot_ahr.include_snapshot.as_deref(), Some("full"));
    assert_eq!(
        snapshot_ahr.carried_blobs,
        Some(expected_snapshot_blobs.len())
    );
    assert_eq!(snapshot_ahr.carried_bytes, Some(expected_snapshot_bytes));

    let ahr_path = temp.path().join("m53-full.ahr");
    fs::write(&ahr_path, &branch_ahr.bytes)?;
    let payload = AhrSnapshotPayloadReader::new(&ahr_path)
        .read_payload()?
        .expect("AHR snapshot payload");
    assert_eq!(
        manifest_blob_sizes(&payload.manifest),
        expected_branch_blobs
    );
    assert_payload_carries_all_manifest_blobs(&payload.manifest, &payload.blobs);
    assert_eq!(payload.index.entries.len(), payload.blobs.len());
    assert!(payload.read_evidence.used_index);
    assert_git_metadata_manifest(&payload.manifest);
    let git_head = manifest_entry(&payload.manifest, ".git/HEAD");
    let git_index = manifest_entry(&payload.manifest, ".git/index");
    let git_object = payload
        .manifest
        .entries
        .iter()
        .find(|entry| {
            entry.kind == AgentHarborFsManifestEntryKind::File
                && entry.path.starts_with(".git/objects/")
        })
        .expect("AHR manifest should contain a .git object file");
    assert!(payload.blobs.contains_key(&git_head.hash));
    assert!(payload.blobs.contains_key(&git_index.hash));
    assert!(payload.blobs.contains_key(&git_object.hash));

    let snapshot_ahr_path = temp.path().join("m53-snapshot-full.ahr");
    fs::write(&snapshot_ahr_path, &snapshot_ahr.bytes)?;
    let snapshot_payload = AhrSnapshotPayloadReader::new(&snapshot_ahr_path)
        .read_payload()?
        .expect("snapshot AHR snapshot payload");
    assert_eq!(
        manifest_blob_sizes(&snapshot_payload.manifest),
        expected_snapshot_blobs
    );
    assert_payload_carries_all_manifest_blobs(&snapshot_payload.manifest, &snapshot_payload.blobs);

    let ahr_bytes = branch_ahr.bytes.clone();
    source_server.stop().await;

    let imported = receiver_client.create_agentharborfs_ahr_import(ahr_bytes).await?;
    let mount_path = PathBuf::from(&imported.mount_path);
    assert_eq!(
        fs::read(mount_path.join("src/lib.rs"))?,
        b"pub fn value() -> &'static str { \"dirty native git\" }\n"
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
        status_output.lines().any(|line| line.ends_with("src/lib.rs")),
        "git status should report the dirty tracked file, got {status_output:?}"
    );
    assert!(
        status_output.lines().any(|line| line == "?? notes.md"),
        "git status should report the untracked file, got {status_output:?}"
    );

    log.record(format!(
        "M53 branch {} exported {} bytes, imported at {}, git log/status succeeded",
        branch.id,
        branch_ahr.bytes.len(),
        mount_path.display()
    ));
    receiver_client.delete_agentharborfs_import(&imported.import_id).await?;
    receiver_server.stop().await;
    Ok(())
}
