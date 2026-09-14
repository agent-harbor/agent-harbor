// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// `ah daemon serve` (the production daemon this harness drives) is currently
// Unix-only (`crates/ah-cli/src/daemon.rs` gates `run_serve` on `#[cfg(unix)]`),
// so this real-daemon-backed e2e suite cannot run on Windows yet. Remove this
// gate once the daemon serve path is ported to Windows.
#![cfg(unix)]

use std::{
    fs::{self, File, metadata},
    io::Write,
    net::SocketAddr,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use ah_rest_api_contract::{
    AgentHarborFsPrefetchRequest, CreateAgentHarborFsBranchRequest,
    CreateAgentHarborFsImportRequest, CreateSnapshotRequest,
};
use ah_rest_client::{AuthConfig, RestClient};
use anyhow::{Context, Result};
use axum::{
    Router,
    body::Body,
    extract::{Path, State},
    http::{HeaderMap, HeaderValue, StatusCode, header::CONTENT_TYPE},
    response::{IntoResponse, Response},
    routing::get,
};
use ide_e2e_harness::ScenarioHarness;
use serde_json::json;
use tokio::{net::TcpListener, task::JoinHandle};
use uuid::Uuid;

const HOST_ID: &str = "acme.ah.example.com";
const DIRECTORY_TOKEN: &str = "directory-token";

struct TestLog {
    path: PathBuf,
    file: File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let mut path = std::env::temp_dir();
        path.push(format!("ah-ide-e2e-{name}-{}.log", Uuid::new_v4()));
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

struct RunningStub {
    base_url: String,
    handle: JoinHandle<()>,
}

impl RunningStub {
    async fn stop(self) {
        self.handle.abort();
        let _ = self.handle.await;
    }
}

#[derive(Clone)]
struct RendezvousState {
    proxy_base_url: String,
    lookup_count: Arc<AtomicUsize>,
}

#[derive(Clone)]
struct ProxyState {
    source_base_url: String,
    manifest_count: Arc<AtomicUsize>,
    blob_count: Arc<AtomicUsize>,
    http: reqwest::Client,
}

#[tokio::test]
async fn e2e_rendezvous_resolves_host() -> Result<()> {
    if !ah_rest_server::agentharborfs_snapshots::agentharborfs_import_mounts_available() {
        ci_skip_tracker::skip!(
            "AgentHarborFS rendezvous import tests require loaded macFUSE on macOS"
        );
    }
    let mut log = TestLog::new("rendezvous-resolves-host");
    let mut source = ScenarioHarness::start(scenario_path()).await?;
    source.health_check().await?;
    let remote = create_remote_branch(source.daemon_base_url()).await?;

    let lookup_count = Arc::new(AtomicUsize::new(0));
    let manifest_count = Arc::new(AtomicUsize::new(0));
    let blob_count = Arc::new(AtomicUsize::new(0));
    let proxy = start_proxy_stub(
        source.daemon_base_url().to_string(),
        Arc::clone(&manifest_count),
        Arc::clone(&blob_count),
    )
    .await?;
    let rendezvous =
        start_rendezvous_stub(proxy.base_url.clone(), Arc::clone(&lookup_count)).await?;
    log.record(format!(
        "source={} proxy={} rendezvous={} branch={}",
        source.daemon_base_url(),
        proxy.base_url,
        rendezvous.base_url,
        remote.branch_id
    ));

    let receiver_config = format!("[rendezvous]\nurl = \"{}\"\n", rendezvous.base_url);
    let mut receiver =
        ScenarioHarness::start_with_daemon_config(scenario_path(), Some(&receiver_config)).await?;
    receiver.health_check().await?;
    let receiver_client = RestClient::from_url(receiver.daemon_base_url(), AuthConfig::default())?;
    let import_url = format!(
        "agent-harbor://fs/branch/{}?host={HOST_ID}",
        remote.branch_id
    );

    let imported = receiver_client
        .create_agentharborfs_import(&CreateAgentHarborFsImportRequest {
            url: import_url.clone(),
            token: None,
            materialization_mode: None,
        })
        .await
        .with_context(|| format!("importing via rendezvous URL {import_url}"))?;
    assert_eq!(imported.branch_id, remote.branch_id);

    let prefetch = receiver_client
        .prefetch_agentharborfs_branch(
            &imported.branch_id,
            &AgentHarborFsPrefetchRequest {
                prefixes: Some(vec!["imports/remote.txt".to_string()]),
                globs: None,
                limit: None,
            },
        )
        .await?;
    assert!(
        prefetch.fetched_blobs >= 1,
        "prefetch should transfer at least one blob: {prefetch:?}"
    );

    let status = receiver_client.get_agentharborfs_branch_status(&imported.branch_id).await?;
    let import = status.import.context("import evidence should be present")?;
    assert_eq!(
        import.source_base_url.trim_end_matches('/'),
        proxy.base_url.trim_end_matches('/')
    );
    assert!(
        import.verified_blobs.iter().any(|blob| blob.hash == remote.remote_hash),
        "verified blob evidence should include fetched remote.txt hash: {import:?}"
    );
    assert_eq!(lookup_count.load(Ordering::SeqCst), 1);
    assert_eq!(manifest_count.load(Ordering::SeqCst), 1);
    assert!(blob_count.load(Ordering::SeqCst) >= 1);

    receiver.shutdown().await?;
    source.shutdown().await?;
    rendezvous.stop().await;
    proxy.stop().await;
    Ok(())
}

struct RemoteBranch {
    branch_id: String,
    remote_hash: String,
    _workspace: tempfile::TempDir,
}

async fn create_remote_branch(base_url: &str) -> Result<RemoteBranch> {
    let workspace = tempfile::tempdir()?;
    let imports = workspace.path().join("imports");
    fs::create_dir_all(&imports)?;
    fs::write(
        imports.join("remote.txt"),
        "remote branch import ok\nsource=rendezvous\n",
    )?;
    let client = RestClient::from_url(base_url, AuthConfig::default())?;
    let snapshot = client
        .create_snapshot(&CreateSnapshotRequest {
            workspace_path: Some(workspace.path().to_string_lossy().to_string()),
            session_id: None,
            branch_id: None,
            name: Some("m39-rendezvous-source".to_string()),
        })
        .await?;
    let branch = client
        .create_agentharborfs_branch(&CreateAgentHarborFsBranchRequest {
            from_snapshot: snapshot.id,
            name: Some("m39-rendezvous-branch".to_string()),
            session_id: None,
        })
        .await?;
    let manifest = client.get_agentharborfs_branch_manifest(&branch.id, None).await?;
    let remote_hash = manifest
        .manifest
        .entries
        .iter()
        .find(|entry| entry.path == "imports/remote.txt")
        .map(|entry| entry.hash.clone())
        .context("manifest should include imports/remote.txt")?;
    Ok(RemoteBranch {
        branch_id: branch.id,
        remote_hash,
        _workspace: workspace,
    })
}

async fn start_rendezvous_stub(
    proxy_base_url: String,
    lookup_count: Arc<AtomicUsize>,
) -> Result<RunningStub> {
    let state = RendezvousState {
        proxy_base_url,
        lookup_count,
    };
    let app = Router::new().route("/hosts/:host_id", get(rendezvous_lookup)).with_state(state);
    start_stub(app).await
}

async fn rendezvous_lookup(
    State(state): State<RendezvousState>,
    Path(host_id): Path<String>,
) -> Response {
    if host_id != HOST_ID {
        return StatusCode::NOT_FOUND.into_response();
    }
    state.lookup_count.fetch_add(1, Ordering::SeqCst);
    axum::Json(json!({
        "proxy": {
            "endpoint": state.proxy_base_url,
            "mode": "relay",
            "sourceHostId": HOST_ID,
            "bearerToken": DIRECTORY_TOKEN
        }
    }))
    .into_response()
}

async fn start_proxy_stub(
    source_base_url: String,
    manifest_count: Arc<AtomicUsize>,
    blob_count: Arc<AtomicUsize>,
) -> Result<RunningStub> {
    let state = ProxyState {
        source_base_url,
        manifest_count,
        blob_count,
        http: reqwest::Client::builder().no_proxy().timeout(Duration::from_secs(10)).build()?,
    };
    let app = Router::new()
        .route(
            "/api/v1/agentharborfs/branches/:id/manifest",
            get(proxy_manifest),
        )
        .route(
            "/api/v1/agentharborfs/blobs/:algorithm/:hash",
            get(proxy_blob),
        )
        .with_state(state);
    start_stub(app).await
}

async fn proxy_manifest(
    State(state): State<ProxyState>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Response {
    match proxy_header_error(&headers) {
        None => {
            state.manifest_count.fetch_add(1, Ordering::SeqCst);
            forward_get(
                &state,
                format!("/api/v1/agentharborfs/branches/{id}/manifest"),
            )
            .await
        }
        Some(status) => status.into_response(),
    }
}

async fn proxy_blob(
    State(state): State<ProxyState>,
    Path((algorithm, hash)): Path<(String, String)>,
    headers: HeaderMap,
) -> Response {
    match proxy_header_error(&headers) {
        None => {
            state.blob_count.fetch_add(1, Ordering::SeqCst);
            forward_get(
                &state,
                format!("/api/v1/agentharborfs/blobs/{algorithm}/{hash}"),
            )
            .await
        }
        Some(status) => status.into_response(),
    }
}

fn proxy_header_error(headers: &HeaderMap) -> Option<StatusCode> {
    let auth = headers.get("authorization").and_then(|value| value.to_str().ok());
    if auth != Some("Bearer directory-token") {
        return Some(StatusCode::UNAUTHORIZED);
    }
    let source_host =
        headers.get("x-agent-harbor-source-host").and_then(|value| value.to_str().ok());
    if source_host != Some(HOST_ID) {
        return Some(StatusCode::BAD_REQUEST);
    }
    let proxy_mode = headers.get("x-agent-harbor-proxy-mode").and_then(|value| value.to_str().ok());
    if proxy_mode != Some("relay") {
        return Some(StatusCode::BAD_REQUEST);
    }
    None
}

async fn forward_get(state: &ProxyState, path: String) -> Response {
    let upstream = format!("{}{}", state.source_base_url, path);
    match state.http.get(upstream).send().await {
        Ok(response) => {
            let status = response.status();
            let content_type = response
                .headers()
                .get(CONTENT_TYPE)
                .cloned()
                .unwrap_or_else(|| HeaderValue::from_static("application/octet-stream"));
            match response.bytes().await {
                Ok(bytes) => {
                    let mut proxied = Body::from(bytes).into_response();
                    *proxied.status_mut() = status;
                    proxied.headers_mut().insert(CONTENT_TYPE, content_type);
                    proxied
                }
                Err(_) => StatusCode::BAD_GATEWAY.into_response(),
            }
        }
        Err(_) => StatusCode::BAD_GATEWAY.into_response(),
    }
}

async fn start_stub(app: Router) -> Result<RunningStub> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr: SocketAddr = listener.local_addr()?;
    let base_url = format!("http://{addr}");
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    Ok(RunningStub { base_url, handle })
}

fn scenario_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("harness crate has parent")
        .join("scenarios")
        .join("remote-branch-import.yaml")
}
