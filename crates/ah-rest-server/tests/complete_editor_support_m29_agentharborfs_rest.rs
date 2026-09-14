// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Every test in this file wires up unix-only APIs (std::os::unix,
// PermissionsExt, UnixStream, tokio::net::UnixStream, libc mmap/iovec);
// nothing here runs on Windows in practice, so gate the whole test
// target on unix to keep the Windows workspace build green.
#![cfg(unix)]

use std::{
    collections::BTreeMap,
    fs::{self, File, metadata},
    io::Write,
    path::{Path, PathBuf},
    time::Duration,
};

use ah_rest_api_contract::{
    AgentHarborFsManifestEntry, AgentHarborFsManifestEntryKind, AgentHarborFsManifestQuery,
    CreateAgentHarborFsBranchRequest, CreateSnapshotRequest,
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
        path.push(format!("ah-rest-m29-{name}-{}.log", Uuid::new_v4()));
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
    create_workspace_with_options(root, false)
}

fn create_workspace_with_symlink(root: &Path) -> anyhow::Result<PathBuf> {
    create_workspace_with_options(root, true)
}

fn create_workspace_with_options(root: &Path, include_symlink: bool) -> anyhow::Result<PathBuf> {
    let workspace = root.join("workspace");
    fs::create_dir_all(workspace.join("src/nested"))?;
    fs::create_dir_all(workspace.join("docs"))?;
    fs::create_dir_all(workspace.join("scripts"))?;
    fs::write(workspace.join("README.md"), b"# demo\n")?;
    fs::write(workspace.join("src/main.rs"), b"fn main() {}\n")?;
    fs::write(
        workspace.join("src/nested/lib.rs"),
        b"pub fn value() -> u8 { 7 }\n",
    )?;
    fs::write(workspace.join("docs/guide.txt"), b"guide\n")?;
    fs::write(workspace.join("scripts/run.sh"), b"#!/bin/sh\nprintf m29\n")?;
    fs::write(workspace.join("blob.bin"), [0, 159, 146, 150, 255, 10])?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::{PermissionsExt, symlink};

        let mut permissions = fs::metadata(workspace.join("scripts/run.sh"))?.permissions();
        permissions.set_mode(0o755);
        fs::set_permissions(workspace.join("scripts/run.sh"), permissions)?;
        if include_symlink {
            symlink("docs/guide.txt", workspace.join("guide-link"))?;
        }
    }
    Ok(workspace)
}

async fn create_branch_for_workspace(
    client: &RestClient,
    workspace: &Path,
) -> anyhow::Result<String> {
    let snapshot = client
        .create_snapshot(&CreateSnapshotRequest {
            workspace_path: Some(workspace.to_string_lossy().to_string()),
            session_id: None,
            branch_id: None,
            name: Some("m29-base".to_string()),
        })
        .await?;
    let branch = client
        .create_agentharborfs_branch(&CreateAgentHarborFsBranchRequest {
            from_snapshot: snapshot.id,
            session_id: None,
            name: Some("m29-branch".to_string()),
        })
        .await?;
    Ok(branch.id)
}

fn file_entry<'a>(
    entries: &'a [AgentHarborFsManifestEntry],
    path: &str,
) -> &'a AgentHarborFsManifestEntry {
    entries
        .iter()
        .find(|entry| entry.path == path && entry.kind == AgentHarborFsManifestEntryKind::File)
        .unwrap_or_else(|| panic!("manifest missing file entry {path}"))
}

#[tokio::test]
async fn e2e_rest_blob_fetch_verifies_hash() -> anyhow::Result<()> {
    let mut log = TestLog::new("blob-fetch");
    let temp = tempfile::tempdir()?;
    let workspace = create_workspace_with_symlink(temp.path())?;
    let server = server_for_temp(temp.path()).await?;
    let client = RestClient::from_url(&server.base_url, AuthConfig::default())?;
    let branch_id = create_branch_for_workspace(&client, &workspace).await?;

    let manifest = client.get_agentharborfs_branch_manifest(&branch_id, None).await?;
    let entry = file_entry(&manifest.manifest.entries, "blob.bin");
    let blob = client.read_agentharborfs_blob("b3", &entry.hash).await?;
    let expected = fs::read(workspace.join("blob.bin"))?;
    assert_eq!(blob.bytes, expected);
    assert_eq!(blake3::hash(&blob.bytes).to_hex().to_string(), entry.hash);
    assert_eq!(blob.algorithm.as_deref(), Some("b3"));
    assert_eq!(blob.hash.as_deref(), Some(entry.hash.as_str()));
    #[cfg(unix)]
    {
        let link = manifest
            .manifest
            .entries
            .iter()
            .find(|entry| {
                entry.path == "guide-link" && entry.kind == AgentHarborFsManifestEntryKind::Symlink
            })
            .expect("manifest missing guide-link symlink entry");
        let target = client.read_agentharborfs_blob("b3", &link.hash).await?;
        assert_eq!(target.bytes, b"docs/guide.txt");
    }

    let http = reqwest::Client::new();
    let unsupported = http
        .get(format!(
            "{}/api/v1/agentharborfs/blobs/sha256/{}",
            server.base_url, entry.hash
        ))
        .send()
        .await?;
    assert_eq!(unsupported.status(), StatusCode::BAD_REQUEST);
    let invalid_hash = http
        .get(format!(
            "{}/api/v1/agentharborfs/blobs/b3/not-a-hash",
            server.base_url
        ))
        .send()
        .await?;
    assert_eq!(invalid_hash.status(), StatusCode::BAD_REQUEST);

    log.record(format!(
        "verified blob {} with {} bytes",
        entry.hash,
        blob.bytes.len()
    ));
    server.stop().await;
    Ok(())
}

#[tokio::test]
async fn e2e_rest_manifest_round_trip() -> anyhow::Result<()> {
    let mut log = TestLog::new("manifest-round-trip");
    let temp = tempfile::tempdir()?;
    let workspace = create_workspace(temp.path())?;
    let server = server_for_temp(temp.path()).await?;
    let client = RestClient::from_url(&server.base_url, AuthConfig::default())?;
    let branch_id = create_branch_for_workspace(&client, &workspace).await?;

    fs::write(
        workspace.join("src/main.rs"),
        b"fn main() { println!(\"m29\"); }\n",
    )?;
    fs::write(
        workspace.join("src/generated.rs"),
        b"pub const GENERATED: bool = true;\n",
    )?;
    let head = client
        .create_snapshot(&CreateSnapshotRequest {
            workspace_path: Some(workspace.to_string_lossy().to_string()),
            session_id: None,
            branch_id: Some(branch_id.clone()),
            name: Some("m29-head".to_string()),
        })
        .await?;

    let branch_manifest = client.get_agentharborfs_branch_manifest(&branch_id, None).await?;
    assert_eq!(
        branch_manifest.etag.as_deref(),
        Some(branch_manifest.manifest.manifest_hash.as_str())
    );
    assert_eq!(branch_manifest.manifest.snapshot_id, head.id);
    #[cfg(unix)]
    {
        let script = file_entry(&branch_manifest.manifest.entries, "scripts/run.sh");
        assert_eq!(script.mode & 0o170000, 0o100000);
    }

    let snapshot_manifest = client.get_agentharborfs_snapshot_manifest(&head.id, None).await?;
    assert_eq!(
        snapshot_manifest.manifest.entries,
        branch_manifest.manifest.entries
    );
    assert_eq!(
        snapshot_manifest.manifest.manifest_hash,
        branch_manifest.manifest.manifest_hash
    );

    let rebuilt = temp.path().join("rebuilt");
    rebuild_from_manifest(&client, &branch_manifest.manifest.entries, &rebuilt).await?;
    assert_eq!(
        collect_tree_bytes(&workspace)?,
        collect_tree_bytes(&rebuilt)?
    );

    let status = client.get_agentharborfs_branch_status(&branch_id).await?;
    assert_eq!(status.branch_id, branch_id);
    assert_eq!(status.head_snapshot_id, head.id);
    assert_eq!(status.source, "local");
    assert_eq!(status.fetch.state, "complete");
    assert_eq!(status.materialization.state, "complete");

    log.record(format!(
        "round-tripped {} manifest entries with hash {}",
        branch_manifest.manifest.entries.len(),
        branch_manifest.manifest.manifest_hash
    ));
    server.stop().await;
    Ok(())
}

#[tokio::test]
async fn e2e_rest_manifest_pagination() -> anyhow::Result<()> {
    let mut log = TestLog::new("manifest-pagination");
    let temp = tempfile::tempdir()?;
    let workspace = create_workspace(temp.path())?;
    for index in 0..6 {
        fs::write(
            workspace.join(format!("src/page-{index}.txt")),
            format!("page {index}\n"),
        )?;
    }

    let server = server_for_temp(temp.path()).await?;
    let client = RestClient::from_url(&server.base_url, AuthConfig::default())?;
    let branch_id = create_branch_for_workspace(&client, &workspace).await?;

    let full = client.get_agentharborfs_branch_manifest(&branch_id, None).await?;
    let mut reassembled = Vec::new();
    let mut cursor = None;
    loop {
        let page = client
            .get_agentharborfs_branch_manifest(
                &branch_id,
                Some(&AgentHarborFsManifestQuery {
                    prefix: None,
                    limit: Some(2),
                    cursor: cursor.clone(),
                    token: None,
                }),
            )
            .await?;
        let next_cursor = page.manifest.next_cursor.clone();
        assert_eq!(page.manifest.manifest_hash, full.manifest.manifest_hash);
        reassembled.extend(page.manifest.entries);
        cursor = next_cursor;
        if cursor.is_none() {
            break;
        }
    }
    assert_eq!(reassembled, full.manifest.entries);

    let prefixed = client
        .get_agentharborfs_branch_manifest(
            &branch_id,
            Some(&AgentHarborFsManifestQuery {
                prefix: Some("src/".to_string()),
                limit: None,
                cursor: None,
                token: None,
            }),
        )
        .await?;
    assert!(prefixed.manifest.entries.iter().all(|entry| entry.path.starts_with("src/")));
    let expected_src = full
        .manifest
        .entries
        .iter()
        .filter(|entry| entry.path.starts_with("src/"))
        .cloned()
        .collect::<Vec<_>>();
    assert_eq!(prefixed.manifest.entries, expected_src);
    assert_eq!(prefixed.manifest.total_entries, expected_src.len());

    log.record(format!(
        "reassembled {} entries across paginated manifest responses",
        reassembled.len()
    ));
    server.stop().await;
    Ok(())
}

async fn rebuild_from_manifest(
    client: &RestClient,
    entries: &[AgentHarborFsManifestEntry],
    target: &Path,
) -> anyhow::Result<()> {
    fs::create_dir_all(target)?;
    for entry in entries {
        let path = target.join(&entry.path);
        match entry.kind {
            AgentHarborFsManifestEntryKind::Directory => fs::create_dir_all(&path)?,
            AgentHarborFsManifestEntryKind::File => {
                if let Some(parent) = path.parent() {
                    fs::create_dir_all(parent)?;
                }
                let blob = client.read_agentharborfs_blob("b3", &entry.hash).await?;
                assert_eq!(blob.bytes.len() as u64, entry.size);
                fs::write(path, blob.bytes)?;
            }
            AgentHarborFsManifestEntryKind::Symlink => {
                if let Some(parent) = path.parent() {
                    fs::create_dir_all(parent)?;
                }
                let blob = client.read_agentharborfs_blob("b3", &entry.hash).await?;
                #[cfg(unix)]
                {
                    use std::ffi::OsString;
                    use std::os::unix::ffi::OsStringExt;

                    std::os::unix::fs::symlink(
                        PathBuf::from(OsString::from_vec(blob.bytes)),
                        path,
                    )?;
                }
            }
        }
    }
    Ok(())
}

#[derive(Debug, PartialEq, Eq)]
enum TreeNode {
    Directory,
    File(Vec<u8>),
    Symlink(Vec<u8>),
}

fn collect_tree_bytes(root: &Path) -> anyhow::Result<BTreeMap<String, TreeNode>> {
    let mut out = BTreeMap::new();
    collect_tree_bytes_inner(root, root, &mut out)?;
    Ok(out)
}

fn collect_tree_bytes_inner(
    root: &Path,
    current: &Path,
    out: &mut BTreeMap<String, TreeNode>,
) -> anyhow::Result<()> {
    let mut entries = fs::read_dir(current)?.collect::<Result<Vec<_>, _>>()?;
    entries.sort_by_key(|entry| entry.file_name());
    for entry in entries {
        let path = entry.path();
        let relative = path.strip_prefix(root)?.to_string_lossy().replace('\\', "/");
        let file_type = fs::symlink_metadata(&path)?.file_type();
        if file_type.is_dir() {
            out.insert(format!("{relative}/"), TreeNode::Directory);
            collect_tree_bytes_inner(root, &path, out)?;
        } else if file_type.is_file() {
            out.insert(relative, TreeNode::File(fs::read(path)?));
        } else if file_type.is_symlink() {
            #[cfg(unix)]
            {
                use std::os::unix::ffi::OsStrExt;

                let target = fs::read_link(path)?;
                out.insert(
                    relative,
                    TreeNode::Symlink(target.as_os_str().as_bytes().to_vec()),
                );
            }
        }
    }
    Ok(())
}
