// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use std::{
    fs::{self, File, metadata},
    io::Write,
    path::{Path, PathBuf},
    time::Duration,
};

use ah_rest_api_contract::{
    AgentHarborFsManifestEntry, AgentHarborFsManifestEntryKind, CreateAgentHarborFsShareRequest,
    CreateSnapshotRequest,
};
use ah_rest_client::{AuthConfig, RestClient};
use ah_rest_server::{
    Server, ServerConfig, dependencies::DefaultServerDependencies, state::AppState,
};
use anyhow::{Context, Result};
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
        path.push(format!(
            "ah-ide-e2e-capability-{name}-{}.log",
            Uuid::new_v4()
        ));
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

struct SharedSnapshot {
    snapshot_id: String,
    file_hash: String,
}

async fn start_server(state: AppState) -> Result<RunningServer> {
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

async fn create_server(temp: &Path) -> Result<RunningServer> {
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

async fn create_shared_snapshot(
    client: &RestClient,
    root: &Path,
    workspace_name: &str,
    contents: &[u8],
) -> Result<SharedSnapshot> {
    let workspace = root.join(workspace_name);
    fs::create_dir_all(workspace.join("src"))?;
    fs::write(workspace.join("src/shared.txt"), contents)?;
    let snapshot = client
        .create_snapshot(&CreateSnapshotRequest {
            workspace_path: Some(workspace.to_string_lossy().to_string()),
            session_id: None,
            branch_id: None,
            name: Some(workspace_name.to_string()),
        })
        .await?;
    let manifest = client.get_agentharborfs_snapshot_manifest(&snapshot.id, None).await?;
    let file_hash = file_entry(&manifest.manifest.entries, "src/shared.txt").hash.clone();
    Ok(SharedSnapshot {
        snapshot_id: snapshot.id,
        file_hash,
    })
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
async fn e2e_capability_token_grants_access() -> Result<()> {
    let mut log = TestLog::new("grants-access");
    let temp = tempfile::tempdir()?;
    let server = create_server(temp.path()).await?;
    let owner = RestClient::from_url(&server.base_url, AuthConfig::default())?;
    let shared = create_shared_snapshot(
        &owner,
        temp.path(),
        "m40-share-source",
        b"capability token ok\n",
    )
    .await?;
    let other = create_shared_snapshot(
        &owner,
        temp.path(),
        "m40-share-other",
        b"capability token other\n",
    )
    .await?;
    let share = owner
        .create_agentharborfs_share(&CreateAgentHarborFsShareRequest {
            identifier: shared.snapshot_id.clone(),
            scope: "snapshot".to_string(),
            ttl: "1s".to_string(),
        })
        .await?;
    log.record(format!(
        "snapshot={} token_id={} blob={}",
        shared.snapshot_id, share.token_id, shared.file_hash
    ));

    let recipient = reqwest::Client::new();
    let manifest = recipient
        .get(format!(
            "{}/api/v1/agentharborfs/snapshots/{}/manifest",
            server.base_url, shared.snapshot_id
        ))
        .query(&[("token", share.token.as_str())])
        .send()
        .await?;
    assert_eq!(manifest.status(), StatusCode::OK);
    let manifest: ah_rest_api_contract::AgentHarborFsManifestResponse = manifest.json().await?;
    assert!(
        manifest.entries.iter().any(|entry| entry.hash == shared.file_hash),
        "shared manifest must expose the expected file blob"
    );

    let blob = recipient
        .get(format!(
            "{}/api/v1/agentharborfs/blobs/b3/{}",
            server.base_url, shared.file_hash
        ))
        .bearer_auth(&share.token)
        .send()
        .await?;
    assert_eq!(blob.status(), StatusCode::OK);
    assert_eq!(blob.bytes().await?.as_ref(), b"capability token ok\n");

    let wrong_manifest = recipient
        .get(format!(
            "{}/api/v1/agentharborfs/snapshots/{}/manifest",
            server.base_url, other.snapshot_id
        ))
        .query(&[("token", share.token.as_str())])
        .send()
        .await?;
    assert_eq!(wrong_manifest.status(), StatusCode::FORBIDDEN);

    let wrong_blob = recipient
        .get(format!(
            "{}/api/v1/agentharborfs/blobs/b3/{}",
            server.base_url, other.file_hash
        ))
        .bearer_auth(&share.token)
        .send()
        .await?;
    assert_eq!(wrong_blob.status(), StatusCode::FORBIDDEN);

    tokio::time::sleep(Duration::from_millis(1200)).await;
    let expired = recipient
        .get(format!(
            "{}/api/v1/agentharborfs/snapshots/{}/manifest",
            server.base_url, shared.snapshot_id
        ))
        .query(&[("token", share.token.as_str())])
        .send()
        .await
        .context("recipient fetch after token expiry")?;
    assert_eq!(expired.status(), StatusCode::FORBIDDEN);

    server.stop().await;
    Ok(())
}

#[tokio::test]
async fn e2e_capability_token_revocation() -> Result<()> {
    let mut log = TestLog::new("revocation");
    let temp = tempfile::tempdir()?;
    let server = create_server(temp.path()).await?;
    let owner = RestClient::from_url(&server.base_url, AuthConfig::default())?;
    let shared = create_shared_snapshot(
        &owner,
        temp.path(),
        "m40-share-revoke-source",
        b"capability token ok\n",
    )
    .await?;
    let share = owner
        .create_agentharborfs_share(&CreateAgentHarborFsShareRequest {
            identifier: shared.snapshot_id.clone(),
            scope: "snapshot".to_string(),
            ttl: "10m".to_string(),
        })
        .await?;
    log.record(format!(
        "snapshot={} token_id={} blob={}",
        shared.snapshot_id, share.token_id, shared.file_hash
    ));

    let recipient = reqwest::Client::new();
    let before_revoke = recipient
        .get(format!(
            "{}/api/v1/agentharborfs/snapshots/{}/manifest",
            server.base_url, shared.snapshot_id
        ))
        .query(&[("token", share.token.as_str())])
        .send()
        .await?;
    assert_eq!(before_revoke.status(), StatusCode::OK);

    let revoked = owner.delete_agentharborfs_share(&share.token_id).await?;
    assert!(revoked.revoked);

    let after_revoke_manifest = recipient
        .get(format!(
            "{}/api/v1/agentharborfs/snapshots/{}/manifest",
            server.base_url, shared.snapshot_id
        ))
        .query(&[("token", share.token.as_str())])
        .send()
        .await?;
    assert_eq!(after_revoke_manifest.status(), StatusCode::FORBIDDEN);

    let after_revoke_blob = recipient
        .get(format!(
            "{}/api/v1/agentharborfs/blobs/b3/{}",
            server.base_url, shared.file_hash
        ))
        .query(&[("token", share.token.as_str())])
        .send()
        .await?;
    assert_eq!(after_revoke_blob.status(), StatusCode::FORBIDDEN);

    server.stop().await;
    Ok(())
}
