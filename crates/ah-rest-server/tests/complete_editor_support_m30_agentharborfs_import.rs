// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Windows: the AgentHarborFS import filesystem mount is FUSE/FSKit-based and the
// server returns 501 "AgentHarborFS import filesystem mounts are implemented on Linux
// and macOS"; the WinFSP port does not yet cover it, so the whole suite (every
// test here exercises the import mount) is gated off on Windows.
#![cfg(not(target_os = "windows"))]

use std::{
    fs::{self, File, metadata},
    io::Write,
    net::SocketAddr,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use ah_rest_api_contract::{
    AgentHarborFsManifestEntry, AgentHarborFsManifestEntryKind, AgentHarborFsPrefetchRequest,
    CreateAgentHarborFsBranchRequest, CreateAgentHarborFsImportRequest, CreateSnapshotRequest,
};
use ah_rest_client::RestClientError;
use ah_rest_client::{AuthConfig, RestClient};
use ah_rest_server::{
    Server, ServerConfig, dependencies::DefaultServerDependencies, state::AppState,
};
use axum::{
    Json, Router,
    body::Body,
    extract::{OriginalUri, State},
    http::{HeaderMap, HeaderName, Method, Response, StatusCode},
    routing::{any, get},
};
use tokio::{net::TcpListener, task::JoinHandle};
use uuid::Uuid;

struct TestLog {
    path: PathBuf,
    file: File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let mut path = std::env::temp_dir();
        path.push(format!("ah-rest-m30-{name}-{}.log", Uuid::new_v4()));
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

#[derive(Default)]
struct ProxyState {
    target_base_url: String,
    blob_requests: AtomicU64,
    requested_hashes: Mutex<Vec<String>>,
    corrupt_hash: Mutex<Option<String>>,
}

struct RunningProxy {
    base_url: String,
    state: Arc<ProxyState>,
    handle: JoinHandle<()>,
}

impl RunningProxy {
    fn blob_requests(&self) -> u64 {
        self.state.blob_requests.load(Ordering::SeqCst)
    }

    fn corrupt_hash(&self, hash: &str) {
        *self.state.corrupt_hash.lock().expect("proxy corrupt lock") = Some(hash.to_string());
    }

    fn requested_hashes(&self) -> Vec<String> {
        self.state.requested_hashes.lock().expect("proxy hashes lock").clone()
    }

    async fn stop(self) {
        self.handle.abort();
        let _ = self.handle.await;
    }
}

async fn start_counting_proxy(target_base_url: String) -> anyhow::Result<RunningProxy> {
    let state = Arc::new(ProxyState {
        target_base_url,
        ..ProxyState::default()
    });
    let app = Router::new()
        .route(
            "/healthz",
            get(|| async { Json(serde_json::json!({"ok": true})) }),
        )
        .fallback(any(proxy_request))
        .with_state(state.clone());
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr: SocketAddr = listener.local_addr()?;
    let handle = tokio::spawn(async move {
        axum::serve(listener, app).await.expect("proxy should run");
    });
    let base_url = format!("http://{addr}");
    wait_for_proxy_health(&base_url).await?;
    Ok(RunningProxy {
        base_url,
        state,
        handle,
    })
}

async fn wait_for_proxy_health(base_url: &str) -> anyhow::Result<()> {
    let client = reqwest::Client::builder().no_proxy().timeout(Duration::from_secs(2)).build()?;
    let healthz = format!("{base_url}/healthz");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);

    loop {
        match client.get(&healthz).send().await {
            Ok(response) if response.status().is_success() => return Ok(()),
            _ if tokio::time::Instant::now() < deadline => {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            _ => anyhow::bail!("proxy did not become healthy at {healthz}"),
        }
    }
}

async fn proxy_request(
    State(state): State<Arc<ProxyState>>,
    method: Method,
    OriginalUri(uri): OriginalUri,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response<Body> {
    let target = format!("{}{}", state.target_base_url, uri);
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(10))
        .build()
        .expect("proxy HTTP client");
    let mut request = client.request(method, target);
    for (name, value) in headers.iter() {
        if is_hop_by_hop_header(name) {
            continue;
        }
        request = request.header(name, value);
    }
    let response = match request.body(body).send().await {
        Ok(response) => response,
        Err(err) => {
            return Response::builder()
                .status(StatusCode::BAD_GATEWAY)
                .body(Body::from(format!("proxy error: {err}")))
                .expect("proxy response");
        }
    };
    let status = response.status();
    let headers = response.headers().clone();
    let mut bytes = response.bytes().await.unwrap_or_default().to_vec();

    if let Some(hash) =
        uri.path().strip_prefix("/api/v1/agentharborfs/blobs/b3/").map(str::to_string)
    {
        state.blob_requests.fetch_add(1, Ordering::SeqCst);
        state.requested_hashes.lock().expect("proxy hashes lock").push(hash.clone());
        if state.corrupt_hash.lock().expect("proxy corrupt lock").as_deref() == Some(&hash) {
            if let Some(first) = bytes.first_mut() {
                *first ^= 0x7f;
            } else {
                bytes.push(0xff);
            }
        }
    }

    let mut builder = Response::builder().status(status);
    for (name, value) in headers.iter() {
        if is_hop_by_hop_header(name) {
            continue;
        }
        builder = builder.header(name, value);
    }
    builder.body(Body::from(bytes)).expect("proxy response")
}

fn is_hop_by_hop_header(name: &HeaderName) -> bool {
    matches!(
        name.as_str().to_ascii_lowercase().as_str(),
        "connection"
            | "host"
            | "keep-alive"
            | "proxy-authenticate"
            | "proxy-authorization"
            | "te"
            | "trailer"
            | "transfer-encoding"
            | "upgrade"
    )
}

fn create_workspace(root: &Path) -> anyhow::Result<PathBuf> {
    let workspace = root.join("workspace");
    fs::create_dir_all(workspace.join("src/nested"))?;
    fs::create_dir_all(workspace.join("target/debug"))?;
    fs::write(workspace.join("README.md"), b"# m30\n")?;
    fs::write(
        workspace.join("src/main.rs"),
        b"fn main() { println!(\"m30\"); }\n",
    )?;
    fs::write(
        workspace.join("src/nested/lib.rs"),
        b"pub fn answer() -> u8 { 30 }\n",
    )?;
    fs::write(
        workspace.join("target/debug/ignored.txt"),
        b"ignored unless recent\n",
    )?;
    fs::write(workspace.join("notes.txt"), b"standard filesystem read\n")?;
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
            name: Some("m30-base".to_string()),
        })
        .await?;
    let branch = client
        .create_agentharborfs_branch(&CreateAgentHarborFsBranchRequest {
            from_snapshot: snapshot.id,
            session_id: None,
            name: Some("m30-branch".to_string()),
        })
        .await?;
    Ok(branch.id)
}

async fn create_snapshot_for_workspace(
    client: &RestClient,
    workspace: &Path,
    name: &str,
) -> anyhow::Result<String> {
    let snapshot = client
        .create_snapshot(&CreateSnapshotRequest {
            workspace_path: Some(workspace.to_string_lossy().to_string()),
            session_id: None,
            branch_id: None,
            name: Some(name.to_string()),
        })
        .await?;
    Ok(snapshot.id)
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

async fn import_branch(
    client: &RestClient,
    branch_id: &str,
    source_base_url: &str,
) -> anyhow::Result<ah_rest_api_contract::CreateAgentHarborFsImportResponse> {
    client
        .create_agentharborfs_import(&CreateAgentHarborFsImportRequest {
            url: format!(
                "agent-harbor://fs/branch/{branch_id}?host={}",
                urlencoding::encode(source_base_url)
            ),
            token: None,
            materialization_mode: None,
        })
        .await
        .map_err(Into::into)
}

async fn import_snapshot(
    client: &RestClient,
    snapshot_id: &str,
    source_base_url: &str,
) -> anyhow::Result<ah_rest_api_contract::CreateAgentHarborFsImportResponse> {
    client
        .create_agentharborfs_import(&CreateAgentHarborFsImportRequest {
            url: format!(
                "agent-harbor://fs/snapshot/{snapshot_id}?host={}",
                urlencoding::encode(source_base_url)
            ),
            token: None,
            materialization_mode: None,
        })
        .await
        .map_err(Into::into)
}

fn read_all_manifest_files(
    mount_path: &Path,
    entries: &[AgentHarborFsManifestEntry],
) -> anyhow::Result<Vec<(String, Vec<u8>)>> {
    let mut reads = Vec::new();
    for entry in entries
        .iter()
        .filter(|entry| entry.kind == AgentHarborFsManifestEntryKind::File)
    {
        reads.push((entry.path.clone(), fs::read(mount_path.join(&entry.path))?));
    }
    Ok(reads)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_agentharborfs_snapshot_import_lazy_fetch() -> anyhow::Result<()> {
    if !ah_rest_server::agentharborfs_snapshots::agentharborfs_import_mounts_available() {
        ci_skip_tracker::skip!("AgentHarborFS import mount tests require loaded macFUSE on macOS");
    }

    let mut log = TestLog::new("snapshot-lazy-fetch");
    let temp = tempfile::tempdir()?;
    let source_workspace = create_workspace(&temp.path().join("source"))?;
    let source_server = server_for_temp(&temp.path().join("source-server")).await?;
    let proxy = start_counting_proxy(source_server.base_url.clone()).await?;
    let receiver_server = server_for_temp(&temp.path().join("receiver-server")).await?;
    let source_client = RestClient::from_url(&source_server.base_url, AuthConfig::default())?;
    let receiver_client = RestClient::from_url(&receiver_server.base_url, AuthConfig::default())?;
    let snapshot_id =
        create_snapshot_for_workspace(&source_client, &source_workspace, "m31-snapshot-source")
            .await?;
    let manifest = source_client.get_agentharborfs_snapshot_manifest(&snapshot_id, None).await?;
    let readme_entry = file_entry(&manifest.manifest.entries, "README.md");

    let import = import_snapshot(&receiver_client, &snapshot_id, &proxy.base_url).await?;
    let mount_path = PathBuf::from(&import.mount_path);
    assert_eq!(import.branch_id, format!("snapshot-{snapshot_id}"));
    assert_eq!(
        import.source_url,
        format!(
            "agent-harbor://fs/snapshot/{snapshot_id}?host={}",
            urlencoding::encode(&proxy.base_url)
        )
    );
    assert!(
        mount_path.join("src").is_dir(),
        "snapshot import should expose the manifest tree"
    );
    assert_eq!(
        proxy.blob_requests(),
        0,
        "snapshot import/readdir must not fetch blobs"
    );

    let readme = fs::read(mount_path.join("README.md"))?;
    assert_eq!(readme, fs::read(source_workspace.join("README.md"))?);
    assert_eq!(
        proxy.requested_hashes(),
        vec![readme_entry.hash.clone()],
        "snapshot file read must fetch the expected source blob"
    );

    let status = receiver_client.get_agentharborfs_branch_status(&import.branch_id).await?;
    let evidence = status.import.expect("snapshot import evidence");
    assert_eq!(evidence.source_branch_id, import.branch_id);
    assert_eq!(evidence.manifest_hash, manifest.manifest.manifest_hash);
    assert!(
        evidence
            .verified_blobs
            .iter()
            .any(|blob| blob.hash == readme_entry.hash && blob.size == readme_entry.size)
    );
    log.record(format!(
        "snapshot import {} mounted {} and verified {}",
        import.import_id,
        mount_path.display(),
        readme_entry.hash
    ));

    receiver_client.delete_agentharborfs_import(&import.import_id).await?;
    proxy.stop().await;
    receiver_server.stop().await;
    source_server.stop().await;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_agentharborfs_import_lazy_fetch() -> anyhow::Result<()> {
    if !ah_rest_server::agentharborfs_snapshots::agentharborfs_import_mounts_available() {
        ci_skip_tracker::skip!("AgentHarborFS import mount tests require loaded macFUSE on macOS");
    }

    let mut log = TestLog::new("lazy-fetch");
    let temp = tempfile::tempdir()?;
    let source_workspace = create_workspace(&temp.path().join("source"))?;
    let source_server = server_for_temp(&temp.path().join("source-server")).await?;
    let proxy = start_counting_proxy(source_server.base_url.clone()).await?;
    let receiver_server = server_for_temp(&temp.path().join("receiver-server")).await?;
    let source_client = RestClient::from_url(&source_server.base_url, AuthConfig::default())?;
    let receiver_client = RestClient::from_url(&receiver_server.base_url, AuthConfig::default())?;
    let branch_id = create_branch_for_workspace(&source_client, &source_workspace).await?;
    let manifest = source_client.get_agentharborfs_branch_manifest(&branch_id, None).await?;
    let main_entry = file_entry(&manifest.manifest.entries, "src/main.rs");

    let import = import_branch(&receiver_client, &branch_id, &proxy.base_url).await?;
    let mount_path = PathBuf::from(&import.mount_path);
    let root_entries = fs::read_dir(&mount_path)?.collect::<Result<Vec<_>, _>>()?;
    assert!(root_entries.iter().any(|entry| entry.file_name() == "src"));
    let metadata = fs::metadata(mount_path.join("src/main.rs"))?;
    assert_eq!(metadata.len(), main_entry.size);
    assert_eq!(
        proxy.blob_requests(),
        0,
        "import/readdir/stat must not fetch blobs"
    );

    let first = fs::read(mount_path.join("src/main.rs"))?;
    assert_eq!(first, fs::read(source_workspace.join("src/main.rs"))?);
    assert_eq!(proxy.blob_requests(), 1, "first read must fetch one blob");
    assert_eq!(proxy.requested_hashes(), vec![main_entry.hash.clone()]);

    let second = fs::read(mount_path.join("src/main.rs"))?;
    assert_eq!(second, first);
    assert_eq!(
        proxy.blob_requests(),
        1,
        "second read must be served from local CAS"
    );

    let status = receiver_client.get_agentharborfs_branch_status(&branch_id).await?;
    let evidence = status.import.expect("import evidence");
    assert_eq!(evidence.source_blob_requests, 1);
    assert!(
        evidence
            .verified_blobs
            .iter()
            .any(|blob| blob.hash == main_entry.hash && blob.size == main_entry.size)
    );
    log.record(format!(
        "import {} read {} via {} source blob request",
        import.import_id, main_entry.hash, evidence.source_blob_requests
    ));

    let deleted = receiver_client.delete_agentharborfs_import(&import.import_id).await?;
    assert_eq!(deleted.import_id, import.import_id);
    assert_eq!(deleted.branch_id, branch_id);
    assert!(deleted.deleted);
    assert!(
        !mount_path.exists(),
        "deleted import mount path should be removed"
    );
    let status_err = receiver_client
        .get_agentharborfs_branch_status(&branch_id)
        .await
        .expect_err("deleted import should unregister imported branch status");
    assert!(
        matches!(
            status_err,
            RestClientError::ServerError {
                status: StatusCode::NOT_FOUND,
                ..
            }
        ),
        "unexpected deleted-import branch status error: {status_err:?}"
    );
    proxy.stop().await;
    receiver_server.stop().await;
    source_server.stop().await;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_agentharborfs_import_tamper_detection() -> anyhow::Result<()> {
    if !ah_rest_server::agentharborfs_snapshots::agentharborfs_import_mounts_available() {
        ci_skip_tracker::skip!("AgentHarborFS import mount tests require loaded macFUSE on macOS");
    }

    let mut log = TestLog::new("tamper-detection");
    let temp = tempfile::tempdir()?;
    let source_workspace = create_workspace(&temp.path().join("source"))?;
    let source_server = server_for_temp(&temp.path().join("source-server")).await?;
    let proxy = start_counting_proxy(source_server.base_url.clone()).await?;
    let receiver_server = server_for_temp(&temp.path().join("receiver-server")).await?;
    let source_client = RestClient::from_url(&source_server.base_url, AuthConfig::default())?;
    let receiver_client = RestClient::from_url(&receiver_server.base_url, AuthConfig::default())?;
    let branch_id = create_branch_for_workspace(&source_client, &source_workspace).await?;
    let manifest = source_client.get_agentharborfs_branch_manifest(&branch_id, None).await?;
    let notes_entry = file_entry(&manifest.manifest.entries, "notes.txt");
    proxy.corrupt_hash(&notes_entry.hash);

    let import = import_branch(&receiver_client, &branch_id, &proxy.base_url).await?;
    let err = fs::read(PathBuf::from(&import.mount_path).join("notes.txt"))
        .expect_err("tampered blob read should fail through filesystem");
    assert!(
        err.raw_os_error() == Some(libc::EIO)
            || matches!(
                err.kind(),
                std::io::ErrorKind::Other | std::io::ErrorKind::InvalidData
            ),
        "unexpected filesystem error kind: {err:?}"
    );
    assert!(
        proxy.blob_requests() >= 1,
        "tampered filesystem read should fetch from source at least once"
    );
    assert!(
        proxy.requested_hashes().iter().all(|hash| hash == &notes_entry.hash),
        "tamper read must only request the corrupted blob"
    );

    let status = receiver_client.get_agentharborfs_branch_status(&branch_id).await?;
    let evidence = status.import.expect("import evidence");
    let mismatch = evidence
        .errors
        .iter()
        .find(|error| error.kind == "hash-mismatch")
        .expect("hash mismatch evidence");
    assert_eq!(mismatch.path.as_deref(), Some("notes.txt"));
    assert_eq!(
        mismatch.expected_hash.as_deref(),
        Some(notes_entry.hash.as_str())
    );
    assert!(mismatch.actual_hash.is_some());
    log.record(format!(
        "tamper detected for {} expected {} actual {:?}",
        mismatch.path.as_deref().unwrap_or_default(),
        notes_entry.hash,
        mismatch.actual_hash
    ));

    receiver_client.delete_agentharborfs_import(&import.import_id).await?;
    proxy.stop().await;
    receiver_server.stop().await;
    source_server.stop().await;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_agentharborfs_import_prefetch() -> anyhow::Result<()> {
    if !ah_rest_server::agentharborfs_snapshots::agentharborfs_import_mounts_available() {
        ci_skip_tracker::skip!("AgentHarborFS import mount tests require loaded macFUSE on macOS");
    }

    let mut log = TestLog::new("prefetch");
    let temp = tempfile::tempdir()?;
    let source_workspace = create_workspace(&temp.path().join("source"))?;
    let source_server = server_for_temp(&temp.path().join("source-server")).await?;
    let proxy = start_counting_proxy(source_server.base_url.clone()).await?;
    let receiver_server = server_for_temp(&temp.path().join("receiver-server")).await?;
    let source_client = RestClient::from_url(&source_server.base_url, AuthConfig::default())?;
    let receiver_client = RestClient::from_url(&receiver_server.base_url, AuthConfig::default())?;
    let branch_id = create_branch_for_workspace(&source_client, &source_workspace).await?;
    let manifest = source_client.get_agentharborfs_branch_manifest(&branch_id, None).await?;
    let import = import_branch(&receiver_client, &branch_id, &proxy.base_url).await?;

    let response = receiver_client
        .prefetch_agentharborfs_branch(&branch_id, &AgentHarborFsPrefetchRequest::default())
        .await?;
    assert!(response.requested_blobs >= 4);
    assert!(response.fetched_blobs >= 4);
    let after_prefetch = proxy.blob_requests();
    assert!(after_prefetch >= 4);

    let reads = read_all_manifest_files(Path::new(&import.mount_path), &manifest.manifest.entries)?;
    assert_eq!(
        proxy.blob_requests(),
        after_prefetch,
        "full workspace reads after prefetch must not fetch from source"
    );
    assert!(reads.iter().any(|(path, _)| path == "src/main.rs"));
    assert!(reads.iter().any(|(path, _)| path == "target/debug/ignored.txt"));

    let status = receiver_client.get_agentharborfs_branch_status(&branch_id).await?;
    assert_eq!(status.fetch.blobs_fetched, status.fetch.blobs_total);
    log.record(format!(
        "prefetched {} blobs then read {} files without more network",
        response.fetched_blobs,
        reads.len()
    ));

    receiver_client.delete_agentharborfs_import(&import.import_id).await?;
    proxy.stop().await;
    receiver_server.stop().await;
    source_server.stop().await;
    Ok(())
}
