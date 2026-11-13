// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Every test in this file wires up unix-only APIs (std::os::unix,
// PermissionsExt, UnixStream, tokio::net::UnixStream, libc mmap/iovec);
// nothing here runs on Windows in practice, so gate the whole test
// target on unix to keep the Windows workspace build green.
#![cfg(unix)]
// Windows: the AHR offline-reproduction test imports the branch via the AgentHarborFS
// import filesystem mount, which is FUSE/FSKit-based. The server returns 501
// "AgentHarborFS import filesystem mounts are implemented on Linux and macOS" because
// the WinFSP port does not yet cover it, so this suite is gated off on Windows.
#![cfg(not(target_os = "windows"))]

use ah_process_output::ReliableOutput;
use std::{
    collections::BTreeSet,
    fs::{self, File, metadata},
    io::Write,
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};

use ah_cli::{
    config::load_config,
    record_snapshot_cmd::{IncludeSnapshotMode, RecordExportArgs, export_record},
    rest_cli::RestTargetArgs,
};
use ah_recorder::AhrSnapshotPayloadReader;
use ah_rest_api_contract::{
    AgentHarborFsManifestEntryKind, CreateAgentHarborFsBranchRequest, CreateSnapshotRequest,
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
        path.push(format!("ah-rest-m33-{name}-{}.log", Uuid::new_v4()));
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

fn deterministic_bytes(len: usize, seed: u64) -> Vec<u8> {
    let mut state = seed;
    let mut out = Vec::with_capacity(len);
    for _ in 0..len {
        state = state.wrapping_mul(6364136223846793005).wrapping_add(1);
        out.push((state >> 32) as u8);
    }
    out
}

fn create_full_workspace(root: &Path) -> anyhow::Result<PathBuf> {
    let workspace = root.join("workspace");
    fs::create_dir_all(workspace.join("src"))?;
    fs::create_dir_all(workspace.join("target/debug"))?;
    fs::create_dir_all(workspace.join("node_modules/cache"))?;
    fs::create_dir_all(workspace.join("docs"))?;
    fs::write(
        workspace.join("Cargo.toml"),
        b"[package]\nname=\"m33\"\nversion=\"0.1.0\"\n",
    )?;
    fs::write(workspace.join("package.json"), b"{\"name\":\"m33\"}\n")?;
    fs::write(workspace.join(".gitignore"), b"target/\nnode_modules/\n")?;
    fs::write(
        workspace.join("src/lib.rs"),
        b"pub fn value() -> &'static str { \"base\" }\n",
    )?;
    fs::write(workspace.join("docs/notes.md"), b"base notes\n")?;

    #[cfg(unix)]
    std::os::unix::fs::symlink("src/lib.rs", workspace.join("lib-link.rs"))?;

    run_git(&workspace, &["init"])?;
    run_git(&workspace, &["config", "user.name", "Agent Harbor"])?;
    run_git(
        &workspace,
        &["config", "user.email", "agent-harbor@example.test"],
    )?;
    run_git(
        &workspace,
        &[
            "add",
            "Cargo.toml",
            "package.json",
            ".gitignore",
            "src/lib.rs",
            "docs/notes.md",
        ],
    )?;
    #[cfg(unix)]
    run_git(&workspace, &["add", "lib-link.rs"])?;
    run_git(&workspace, &["commit", "-m", "base"])?;

    fs::write(
        workspace.join("src/lib.rs"),
        b"pub fn value() -> &'static str { \"dirty full payload\" }\n",
    )?;
    fs::write(workspace.join("docs/notes.md"), b"dirty tracked notes\n")?;
    fs::write(
        workspace.join("docs/untracked.md"),
        b"untracked working tree input\n",
    )?;
    fs::write(
        workspace.join("target/debug/generated.bin"),
        deterministic_bytes(6 * 1024 * 1024, 0xfeed_cafe),
    )?;
    fs::write(
        workspace.join("node_modules/cache/generated.js"),
        deterministic_bytes(2 * 1024 * 1024, 0x1234_9876),
    )?;
    Ok(workspace)
}

async fn create_session_branch(
    client: &RestClient,
    workspace: &Path,
    session_id: &str,
) -> anyhow::Result<String> {
    let snapshot = client
        .create_snapshot(&CreateSnapshotRequest {
            workspace_path: Some(workspace.to_string_lossy().to_string()),
            session_id: Some(session_id.to_string()),
            branch_id: None,
            name: Some("m33-head".to_string()),
        })
        .await?;
    let branch = client
        .create_agentharborfs_branch(&CreateAgentHarborFsBranchRequest {
            from_snapshot: snapshot.id,
            session_id: Some(session_id.to_string()),
            name: Some("m33-branch".to_string()),
        })
        .await?;
    Ok(branch.id)
}

async fn export_mode(
    base_url: &str,
    session_id: &str,
    include_snapshot: IncludeSnapshotMode,
    out: PathBuf,
) -> anyhow::Result<()> {
    let config = load_config(None, None, None)?.config;
    export_record(
        RecordExportArgs {
            session_id: session_id.to_string(),
            include_snapshot,
            out,
            rest: RestTargetArgs {
                server: None,
                remote_server: Some(base_url.to_string()),
                api_key: None,
                bearer_token: None,
                team: None,
                api_base_url: None,
            },
        },
        &config,
        true,
    )
    .await
}

fn collect_relative_paths(root: &Path) -> anyhow::Result<BTreeSet<String>> {
    let mut paths = BTreeSet::new();
    collect_relative_paths_inner(root, root, &mut paths)?;
    Ok(paths)
}

fn collect_relative_paths_inner(
    root: &Path,
    current: &Path,
    paths: &mut BTreeSet<String>,
) -> anyhow::Result<()> {
    let mut children = fs::read_dir(current)?.collect::<Result<Vec<_>, _>>()?;
    children.sort_by_key(|entry| entry.file_name());
    for child in children {
        let path = child.path();
        let relative = path.strip_prefix(root)?.to_string_lossy().replace('\\', "/");
        paths.insert(relative);
        if fs::symlink_metadata(&path)?.is_dir() {
            collect_relative_paths_inner(root, &path, paths)?;
        }
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_ahr_full_offline_reproduction() -> anyhow::Result<()> {
    if !ah_rest_server::agentharborfs_snapshots::agentharborfs_import_mounts_available() {
        ci_skip_tracker::skip!(
            "AgentHarborFS AHR import mount tests require loaded macFUSE on macOS"
        );
    }

    let mut log = TestLog::new("offline-reproduction");
    let temp = tempfile::tempdir()?;
    let source_server = server_for_temp(&temp.path().join("source")).await?;
    let receiver_server = server_for_temp(&temp.path().join("receiver")).await?;
    let source_client = RestClient::from_url(&source_server.base_url, AuthConfig::default())?;
    let receiver_client = RestClient::from_url(&receiver_server.base_url, AuthConfig::default())?;

    let session_id = "m33-full-offline-reproduction";
    let workspace = create_full_workspace(temp.path())?;
    let branch_id = create_session_branch(&source_client, &workspace, session_id).await?;
    let manifest = source_client
        .get_agentharborfs_branch_manifest(&branch_id, None)
        .await?
        .manifest;

    let full_ahr = temp.path().join("full.ahr");
    let slim_ahr = temp.path().join("slim.ahr");
    export_mode(
        &source_server.base_url,
        session_id,
        IncludeSnapshotMode::Full,
        full_ahr.clone(),
    )
    .await?;
    export_mode(
        &source_server.base_url,
        session_id,
        IncludeSnapshotMode::Slim,
        slim_ahr.clone(),
    )
    .await?;

    let generated_entry = manifest
        .entries
        .iter()
        .find(|entry| entry.path == "target/debug/generated.bin")
        .expect("generated target entry");
    let full_payload = AhrSnapshotPayloadReader::new(&full_ahr)
        .read_payload()?
        .expect("full AHR snapshot payload");
    let slim_payload = AhrSnapshotPayloadReader::new(&slim_ahr)
        .read_payload()?
        .expect("slim AHR snapshot payload");
    assert!(
        full_payload.blobs.contains_key(&generated_entry.hash),
        "full mode must carry default-excluded generated content"
    );
    assert!(
        !slim_payload.blobs.contains_key(&generated_entry.hash),
        "slim mode must continue omitting default-excluded generated content"
    );
    assert!(full_payload.read_evidence.used_index);
    assert_eq!(
        full_payload.read_evidence.indexed_blob_reads,
        full_payload.index.entries.len() as u64
    );

    source_server.stop().await;

    let imported = receiver_client.create_agentharborfs_ahr_import(fs::read(&full_ahr)?).await?;
    let mount_path = PathBuf::from(&imported.mount_path);
    let mounted_paths = collect_relative_paths(&mount_path)?;
    for entry in &manifest.entries {
        assert!(
            mounted_paths.contains(&entry.path),
            "manifest path '{}' must be visible through readdir traversal",
            entry.path
        );
        let source_path = workspace.join(&entry.path);
        let mounted_path = mount_path.join(&entry.path);
        match entry.kind {
            AgentHarborFsManifestEntryKind::Directory => {
                assert!(
                    mounted_path.is_dir(),
                    "{} should be a directory",
                    entry.path
                );
            }
            AgentHarborFsManifestEntryKind::File => {
                assert_eq!(
                    fs::read(&mounted_path)?,
                    fs::read(&source_path)?,
                    "{} should reproduce byte-identically",
                    entry.path
                );
            }
            AgentHarborFsManifestEntryKind::Symlink => {
                #[cfg(unix)]
                assert_eq!(
                    fs::read_link(&mounted_path)?,
                    fs::read_link(&source_path)?,
                    "{} symlink target should reproduce byte-identically",
                    entry.path
                );
            }
        }
    }

    let status = receiver_client.get_agentharborfs_branch_status(&imported.branch_id).await?;
    let evidence = status.import.expect("AHR import evidence");
    assert_eq!(evidence.source_blob_requests, 0);
    assert_eq!(evidence.errors, Vec::new());
    assert_eq!(
        evidence.snapshot_index_entries,
        full_payload.index.entries.len()
    );
    assert_eq!(
        evidence.snapshot_index_blob_reads,
        full_payload.index.entries.len() as u64
    );
    assert!(
        evidence.local_blob_hits > 0,
        "offline full import should serve reads from receiver-local carried blobs"
    );

    log.record(format!(
        "full AHR {} imported branch {} at {} with {} indexed blobs",
        full_ahr.display(),
        imported.branch_id,
        mount_path.display(),
        full_payload.index.entries.len()
    ));
    receiver_client.delete_agentharborfs_import(&imported.import_id).await?;
    receiver_server.stop().await;
    Ok(())
}
