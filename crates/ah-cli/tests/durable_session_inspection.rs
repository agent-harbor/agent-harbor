// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Production-path regression coverage for terminal VM/devcontainer session
//! inspection. The real REST server performs capture and teardown; the real
//! `ah` binary then reads the captured state after the server is reopened.

use ah_process_output::ReliableOutput;
use std::fs::{self, File, OpenOptions, metadata};
use std::io::Write as _;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ah_connectivity::install_default_crypto_provider;
use ah_executor_control_proto::{
    AgentExitPayload, PullRpcError, PullRpcRequest, PullRpcResponse, SessionDiffPathPayload,
    SessionDiffPayload, SessionFilePayload, read_message, write_message,
};
use ah_local_db::test_insert_minimal_session_row;
use ah_rest_server::durable_session_inspection::DurableSessionInspectionStore;
use ah_rest_server::executor_presence::{ExecutorPresenceRegistry, PresenceConfig};
use ah_rest_server::executor_routing::{
    ExecutorPullClient, ExecutorRoute, ExecutorSessionRouter, PullClientError, StaticExecutorRouter,
};
use ah_rest_server::models::SessionStore;
use ah_rest_server::state::AppState;
use ah_rest_server::vm_session_launcher::{VmLaunchSpec, VmSessionLauncher};
use ah_rest_server::{
    DeploymentMode, Server, ServerConfig, dependencies::DefaultServerDependencies,
};
use anyhow::{Context as _, Result, bail};
use async_trait::async_trait;
use base64::{Engine as _, engine::general_purpose::STANDARD as B64};
use jsonwebtoken::{EncodingKey, Header, encode};
use quinn::{ClientConfig as QuicClientConfig, Endpoint, ServerConfig as QuicServerConfig};
use rcgen::generate_simple_self_signed;
use reqwest::{Client, StatusCode, header};
use rustls::RootCertStore;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use serde::Serialize;
use serde_json::{Value, json};
use tokio::sync::Notify;
use tokio::task::{AbortHandle, JoinHandle};
use uuid::Uuid;

const PARENT_SESSION_ID: &str = "review-parent-durable-inspection";
const VM_NAME: &str = "durable-inspection-devcontainer";
const FILE_PATH: &str = "src/lib.rs";
const SECOND_FILE_PATH: &str = "docs/notes.txt";
const FROM_SNAPSHOT: &str = "snap-before";
const TO_SNAPSHOT: &str = "snap-after";
const FILE_BODY: &[u8] = b"hello\n";
const SECOND_FILE_BODY: &[u8] = b"notes\n";
const CONTENT_TYPE: &str = "text/plain; charset=utf-8";
const JWT_SECRET: &str = "durable-session-inspection-test-secret";
const OWNER_TENANT_ID: &str = "22222222-2222-2222-2222-222222222222";
const ATTACKER_TENANT_ID: &str = "11111111-1111-1111-1111-111111111111";

fn fixture_diff() -> String {
    format!(
        "{}{}",
        fixture_file_diff(FILE_PATH),
        fixture_file_diff(SECOND_FILE_PATH)
    )
}

fn fixture_file_diff(path: &str) -> String {
    match path {
        FILE_PATH => "diff --git a/src/lib.rs b/src/lib.rs\n--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -1 +1 @@\n-old\n+hello\n"
            .to_string(),
        SECOND_FILE_PATH => "diff --git a/docs/notes.txt b/docs/notes.txt\nnew file mode 100644\n--- /dev/null\n+++ b/docs/notes.txt\n@@ -0,0 +1 @@\n+notes\n"
            .to_string(),
        other => panic!("unknown fixture path: {other}"),
    }
}

struct TestLog {
    path: PathBuf,
    file: File,
    completed: bool,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "ah-cli-durable-session-inspection-{name}-{}.log",
            Uuid::new_v4()
        ));
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            options.mode(0o600);
        }
        let mut file = options.open(&path).expect("create unique private integration test log");
        writeln!(file, "test={name}").expect("initialize integration test log");
        Self {
            path,
            file,
            completed: false,
        }
    }

    fn record(&mut self, message: impl AsRef<str>) {
        writeln!(self.file, "{}", message.as_ref()).expect("write integration test log");
    }

    fn complete(&mut self) {
        self.completed = true;
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if !self.completed {
            let size = metadata(&self.path).map(|value| value.len()).unwrap_or(0);
            let _ = writeln!(
                std::io::stderr(),
                "test log: {} ({size} bytes)",
                self.path.display()
            );
        }
    }
}

#[derive(Clone)]
struct FixturePullClient {
    expected_session_id: Arc<Mutex<Option<String>>>,
    available: Arc<AtomicBool>,
    calls: Arc<Mutex<Vec<String>>>,
    malformed_base64: bool,
    block_execute_agent: bool,
    execute_agent_started: Arc<AtomicBool>,
    execute_agent_started_notify: Arc<Notify>,
    execute_agent_released: Arc<AtomicBool>,
    execute_agent_release_notify: Arc<Notify>,
}

impl FixturePullClient {
    fn new(malformed_base64: bool, block_execute_agent: bool) -> Arc<Self> {
        Arc::new(Self {
            expected_session_id: Arc::new(Mutex::new(None)),
            available: Arc::new(AtomicBool::new(true)),
            calls: Arc::new(Mutex::new(Vec::new())),
            malformed_base64,
            block_execute_agent,
            execute_agent_started: Arc::new(AtomicBool::new(false)),
            execute_agent_started_notify: Arc::new(Notify::new()),
            execute_agent_released: Arc::new(AtomicBool::new(!block_execute_agent)),
            execute_agent_release_notify: Arc::new(Notify::new()),
        })
    }

    fn bind_session(&self, session_id: String) {
        *self.expected_session_id.lock().expect("expected session mutex") = Some(session_id);
        self.available.store(true, Ordering::SeqCst);
        self.execute_agent_started.store(false, Ordering::SeqCst);
        self.execute_agent_released.store(!self.block_execute_agent, Ordering::SeqCst);
    }

    fn make_unavailable(&self) {
        self.available.store(false, Ordering::SeqCst);
    }

    fn call_count(&self) -> usize {
        self.calls.lock().expect("fixture call mutex").len()
    }

    fn calls(&self) -> Vec<String> {
        self.calls.lock().expect("fixture call mutex").clone()
    }

    async fn wait_for_execute_agent(&self) {
        loop {
            let notified = self.execute_agent_started_notify.notified();
            if self.execute_agent_started.load(Ordering::SeqCst) {
                return;
            }
            notified.await;
        }
    }

    fn release_execute_agent(&self) {
        self.execute_agent_released.store(true, Ordering::SeqCst);
        self.execute_agent_release_notify.notify_waiters();
    }

    async fn await_execute_agent_release(&self) {
        loop {
            let notified = self.execute_agent_release_notify.notified();
            if self.execute_agent_released.load(Ordering::SeqCst) {
                return;
            }
            notified.await;
        }
    }

    fn expected_session(&self) -> Result<String, PullClientError> {
        self.expected_session_id
            .lock()
            .expect("expected session mutex")
            .clone()
            .ok_or_else(|| PullClientError::Transport("fixture session is not bound".to_string()))
    }

    fn verify_session(&self, session_id: &str) -> Result<(), PullClientError> {
        let expected = self.expected_session()?;
        if session_id != expected {
            return Err(PullClientError::Responder {
                code: "wrong_session".to_string(),
                message: format!("expected '{expected}', got '{session_id}'"),
            });
        }
        Ok(())
    }
}

#[async_trait]
impl ExecutorPullClient for FixturePullClient {
    async fn call(&self, request: PullRpcRequest) -> Result<PullRpcResponse, PullClientError> {
        self.calls
            .lock()
            .expect("fixture call mutex")
            .push(request.method_name().to_string());
        if !self.available.load(Ordering::SeqCst) {
            return Err(PullClientError::Transport(
                "fixture executor has been torn down".to_string(),
            ));
        }

        match request {
            PullRpcRequest::ExecuteAgent { session_id, .. } => {
                let session_id = session_id.ok_or_else(|| PullClientError::Responder {
                    code: "missing_session".to_string(),
                    message: "ExecuteAgent did not carry the launch session id".to_string(),
                })?;
                self.verify_session(&session_id)?;
                self.execute_agent_started.store(true, Ordering::SeqCst);
                self.execute_agent_started_notify.notify_waiters();
                self.await_execute_agent_release().await;
                Ok(PullRpcResponse::AgentExited(AgentExitPayload {
                    exit_code: 0,
                    stdout: "fixture agent completed\n".to_string(),
                    stderr: String::new(),
                    output_files: Vec::new(),
                }))
            }
            PullRpcRequest::GetSessionDiff { session_id } => {
                self.verify_session(&session_id)?;
                Ok(PullRpcResponse::SessionDiff(SessionDiffPayload {
                    session_id,
                    from_snapshot_id: FROM_SNAPSHOT.to_string(),
                    to_snapshot_id: TO_SNAPSHOT.to_string(),
                    diff: fixture_diff(),
                    stat: " docs/notes.txt | 1 +\n src/lib.rs | 2 +-".to_string(),
                    files_changed: 2,
                    lines_added: 2,
                    lines_removed: 1,
                    files: vec![
                        json!({
                            "path": FILE_PATH,
                            "status": "modified",
                            "linesAdded": 1,
                            "linesRemoved": 1,
                            "binary": false
                        }),
                        json!({
                            "path": SECOND_FILE_PATH,
                            "status": "added",
                            "linesAdded": 1,
                            "linesRemoved": 0,
                            "binary": false
                        }),
                    ],
                }))
            }
            PullRpcRequest::GetSessionDiffPath { session_id, path } => {
                self.verify_session(&session_id)?;
                if path != FILE_PATH && path != SECOND_FILE_PATH {
                    return Ok(PullRpcResponse::Error(PullRpcError::not_found(format!(
                        "unknown fixture path '{path}'"
                    ))));
                }
                Ok(PullRpcResponse::SessionDiffPath(SessionDiffPathPayload {
                    session_id,
                    diff: fixture_file_diff(&path),
                    path,
                }))
            }
            PullRpcRequest::ReadSessionFile { session_id, path } => {
                self.verify_session(&session_id)?;
                let body = match path.as_str() {
                    FILE_PATH => FILE_BODY,
                    SECOND_FILE_PATH => SECOND_FILE_BODY,
                    _ => {
                        return Ok(PullRpcResponse::Error(PullRpcError::not_found(format!(
                            "unknown fixture path '{path}'"
                        ))));
                    }
                };
                let bytes_b64 = if self.malformed_base64 {
                    "%%%=".to_string()
                } else {
                    B64.encode(body)
                };
                Ok(PullRpcResponse::SessionFile(SessionFilePayload {
                    session_id,
                    path,
                    snapshot_id: TO_SNAPSHOT.to_string(),
                    content_type: CONTENT_TYPE.to_string(),
                    size_bytes: body.len() as u64,
                    bytes_b64,
                }))
            }
            _ => Ok(PullRpcResponse::Error(PullRpcError::not_implemented(
                "fixture supports terminal session inspection only",
            ))),
        }
    }
}

struct FixtureQuicRuntime {
    host_endpoint: Endpoint,
    executor_endpoint: Endpoint,
    host_connection: quinn::Connection,
    executor_connection: quinn::Connection,
    responder: JoinHandle<Result<()>>,
}

impl FixtureQuicRuntime {
    async fn stop(self) -> Result<()> {
        self.host_connection.close(0u32.into(), b"fixture teardown");
        self.executor_connection.close(0u32.into(), b"fixture teardown");
        self.host_endpoint.close(0u32.into(), b"fixture teardown");
        self.executor_endpoint.close(0u32.into(), b"fixture teardown");
        match tokio::time::timeout(Duration::from_secs(2), self.responder).await {
            Ok(result) => result.context("join fixture executor responder")?,
            Err(_) => bail!("fixture executor responder did not stop after QUIC teardown"),
        }
    }
}

fn fixture_quic_server_endpoint() -> Result<(Endpoint, CertificateDer<'static>)> {
    install_default_crypto_provider();
    let rcgen::CertifiedKey { cert, key_pair } =
        generate_simple_self_signed(vec!["durable-inspection.test".to_string()])?;
    let cert_der = cert.der().clone();
    let private_key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key_pair.serialize_der()));
    let mut crypto = rustls::ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(vec![cert_der.clone()], private_key)?;
    crypto.alpn_protocols = vec![b"hq-29".to_vec()];
    let server_config = QuicServerConfig::with_crypto(Arc::new(
        quinn::crypto::rustls::QuicServerConfig::try_from(crypto)?,
    ));
    let listen_addr: SocketAddr = "127.0.0.1:0".parse()?;
    Ok((Endpoint::server(server_config, listen_addr)?, cert_der))
}

fn fixture_quic_client_endpoint(server_cert: CertificateDer<'static>) -> Result<Endpoint> {
    install_default_crypto_provider();
    let mut roots = RootCertStore::empty();
    roots.add(server_cert)?;
    let mut crypto = rustls::ClientConfig::builder()
        .with_root_certificates(roots)
        .with_no_client_auth();
    crypto.alpn_protocols = vec![b"hq-29".to_vec()];
    let client_config = QuicClientConfig::new(Arc::new(
        quinn::crypto::rustls::QuicClientConfig::try_from(crypto)?,
    ));
    let mut endpoint = Endpoint::client("127.0.0.1:0".parse()?)?;
    endpoint.set_default_client_config(client_config);
    Ok(endpoint)
}

async fn start_fixture_quic(client: Arc<FixturePullClient>) -> Result<FixtureQuicRuntime> {
    let (executor_endpoint, server_cert) = fixture_quic_server_endpoint()?;
    let executor_addr = executor_endpoint.local_addr()?;
    let host_endpoint = fixture_quic_client_endpoint(server_cert)?;
    let connecting = host_endpoint.connect(executor_addr, "durable-inspection.test")?;
    let accept = async {
        let incoming = executor_endpoint
            .accept()
            .await
            .context("fixture executor endpoint closed before accepting host")?;
        incoming.await.context("accept fixture host QUIC connection")
    };
    let (host_connection, executor_connection) = tokio::try_join!(
        async { connecting.await.context("connect fixture host to executor") },
        accept,
    )?;
    let responder_connection = executor_connection.clone();
    let responder =
        tokio::spawn(async move { serve_fixture_executor(responder_connection, client).await });
    Ok(FixtureQuicRuntime {
        host_endpoint,
        executor_endpoint,
        host_connection,
        executor_connection,
        responder,
    })
}

async fn serve_fixture_executor(
    connection: quinn::Connection,
    client: Arc<FixturePullClient>,
) -> Result<()> {
    loop {
        let (mut send, mut recv) = match connection.accept_bi().await {
            Ok(streams) => streams,
            Err(_) if connection.close_reason().is_some() => return Ok(()),
            Err(error) => return Err(error).context("accept fixture pull-RPC stream"),
        };
        let request: PullRpcRequest = read_message(&mut recv).await?;
        let response = client.call(request).await.unwrap_or_else(|error| {
            PullRpcResponse::Error(PullRpcError::internal(error.to_string()))
        });
        write_message(&mut send, &response).await?;
        send.finish().context("finish fixture pull-RPC response")?;
    }
}

struct TerminalFixtureLauncher {
    presence: Arc<ExecutorPresenceRegistry>,
    client: Arc<FixturePullClient>,
    quic: Mutex<Option<FixtureQuicRuntime>>,
    active: AtomicBool,
    teardown_calls: AtomicUsize,
}

impl TerminalFixtureLauncher {
    fn new(presence: Arc<ExecutorPresenceRegistry>, client: Arc<FixturePullClient>) -> Arc<Self> {
        Arc::new(Self {
            presence,
            client,
            quic: Mutex::new(None),
            active: AtomicBool::new(false),
            teardown_calls: AtomicUsize::new(0),
        })
    }

    fn teardown_count(&self) -> usize {
        self.teardown_calls.load(Ordering::SeqCst)
    }
}

#[async_trait]
impl VmSessionLauncher for TerminalFixtureLauncher {
    async fn launch(&self, spec: &VmLaunchSpec) -> Result<(), String> {
        if self.active.swap(true, Ordering::SeqCst) {
            return Err("fixture resource was already active".to_string());
        }
        let session_id = format!("vm-session-{}-{}", spec.vm_name, spec.bootstrap_jti);
        self.client.bind_session(session_id.clone());
        let runtime = match start_fixture_quic(self.client.clone()).await {
            Ok(runtime) => runtime,
            Err(error) => {
                self.active.store(false, Ordering::SeqCst);
                return Err(format!("start fixture executor QUIC transport: {error:#}"));
            }
        };
        self.presence
            .set_authorized_connection(&spec.vm_name, &spec.org_id, runtime.host_connection.clone())
            .await;
        *self.quic.lock().expect("fixture QUIC runtime mutex") = Some(runtime);
        self.presence.register(&spec.vm_name, &spec.vm_name, Instant::now()).await;
        Ok(())
    }

    async fn teardown(&self, spec: &VmLaunchSpec) -> Result<(), String> {
        if self.active.swap(false, Ordering::SeqCst) {
            self.client.make_unavailable();
            self.teardown_calls.fetch_add(1, Ordering::SeqCst);
        }
        let runtime = self.quic.lock().expect("fixture QUIC runtime mutex").take();
        if let Some(runtime) = runtime {
            self.presence
                .forget_connection_if_matches(
                    &ah_local_db::OwnedExecutor::in_org(spec.vm_name.clone(), spec.org_id.clone()),
                    &runtime.host_connection,
                )
                .await;
            runtime
                .stop()
                .await
                .map_err(|error| format!("stop fixture executor QUIC transport: {error:#}"))?;
        }
        Ok(())
    }
}

struct RunningServer {
    base_url: String,
    handle: JoinHandle<()>,
    background: Vec<AbortHandle>,
}

impl RunningServer {
    async fn stop(self) {
        self.handle.abort();
        let _ = self.handle.await;
        for handle in self.background {
            handle.abort();
        }
    }
}

async fn start_server(state: AppState, background: Vec<AbortHandle>) -> Result<RunningServer> {
    let mut config = state.config.clone();
    config.bind_addr = "127.0.0.1:0".parse()?;
    let server = Server::with_state(config, state).await?;
    let bound = server.bind().await?;
    let base_url = format!("http://{}", bound.local_addr());
    let handle = tokio::spawn(async move {
        bound.serve().await.expect("serve durable inspection test requests");
    });
    wait_for_health(&base_url).await;
    Ok(RunningServer {
        base_url,
        handle,
        background,
    })
}

async fn wait_for_health(base_url: &str) {
    let client = Client::new();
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
            "REST server did not become healthy at {healthz}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

struct LaunchHarness {
    server: RunningServer,
    config: ServerConfig,
    session_store: Arc<dyn SessionStore>,
    router: Arc<StaticExecutorRouter>,
    launcher: Arc<TerminalFixtureLauncher>,
    pull_client: Arc<FixturePullClient>,
}

async fn start_launch_harness(
    temp: &Path,
    malformed_base64: bool,
    block_execute_agent: bool,
) -> Result<LaunchHarness> {
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse()?,
        database_path: temp.join("rest.sqlite").to_string_lossy().into_owned(),
        recordings_dir: Some(temp.join("recordings")),
        enable_cors: true,
        deployment_mode: DeploymentMode::MultiTenant,
        jwt_secret: Some(JWT_SECRET.to_string()),
        ..ServerConfig::default()
    };
    let deps = DefaultServerDependencies::new_read_only(config.clone()).await?;
    let (mut state, background) = deps.into_state_with_abort_handles();

    let presence = Arc::new(ExecutorPresenceRegistry::new(
        PresenceConfig::tight_for_tests(),
    ));
    let router = Arc::new(StaticExecutorRouter::new());
    let pull_client = FixturePullClient::new(malformed_base64, block_execute_agent);
    let launcher = TerminalFixtureLauncher::new(presence.clone(), pull_client.clone());
    state.executor_presence = presence;
    state.executor_session_router = Some(router.clone() as Arc<dyn ExecutorSessionRouter>);
    state.vm_session_launcher = launcher.clone();
    let session_store = state.session_store.clone();
    test_insert_minimal_session_row(state.db.pool(), PARENT_SESSION_ID, OWNER_TENANT_ID)
        .await
        .context("seed parent recording session")?;

    let server = start_server(state, background).await?;
    Ok(LaunchHarness {
        server,
        config,
        session_store,
        router,
        launcher,
        pull_client,
    })
}

async fn launch_terminal_session(
    base_url: &str,
    bearer: &str,
    log: &mut TestLog,
) -> Result<String> {
    let (status, body) = request_terminal_session(base_url, bearer).await?;
    validate_terminal_launch_response(status, &body, log)
}

async fn request_terminal_session(base_url: &str, bearer: &str) -> Result<(StatusCode, Value)> {
    let response = Client::new()
        .post(format!("{base_url}/api/v1/vm-sessions/launch"))
        .bearer_auth(bearer)
        .json(&json!({
            "vm_orchestrator": "devcontainer",
            "vm_name": VM_NAME,
            "agent": "codex",
            "parent_session_id": PARENT_SESSION_ID,
            "server_url": "http://127.0.0.1:9",
            "org_id": OWNER_TENANT_ID,
            "enrollment_timeout_ms": 2_000
        }))
        .send()
        .await?;
    let status = response.status();
    let body: Value = response.json().await?;
    Ok((status, body))
}

fn validate_terminal_launch_response(
    status: StatusCode,
    body: &Value,
    log: &mut TestLog,
) -> Result<String> {
    log.record(format!("launch status={status} body={body}"));
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["status"], "agent_exited");
    assert_eq!(body["exit_code"], 0);
    assert_eq!(body["stdout"], "fixture agent completed\n");
    body["session_id"]
        .as_str()
        .map(str::to_string)
        .context("launch response session_id")
}

fn snapshot(id: &str) -> Value {
    json!({"kind": "snapshot", "id": id, "contentId": id})
}

fn expected_stat() -> Value {
    json!({
        "path": FILE_PATH,
        "status": "modified",
        "linesAdded": 1,
        "linesRemoved": 1,
        "binary": false
    })
}

fn expected_second_stat() -> Value {
    json!({
        "path": SECOND_FILE_PATH,
        "status": "added",
        "linesAdded": 1,
        "linesRemoved": 0,
        "binary": false
    })
}

fn expected_diff(session_id: &str) -> Value {
    json!({
        "subject": {"kind": "session", "id": session_id},
        "from": snapshot(FROM_SNAPSHOT),
        "to": snapshot(TO_SNAPSHOT),
        "diff": fixture_diff(),
        "stat": " docs/notes.txt | 1 +\n src/lib.rs | 2 +-",
        "filesChanged": 2,
        "linesAdded": 2,
        "linesRemoved": 1,
        "files": [expected_stat(), expected_second_stat()]
    })
}

fn expected_metadata_for(session_id: &str, path: &str) -> Value {
    let (status, lines_added, lines_removed, size_bytes) = match path {
        FILE_PATH => ("modified", 1, 1, FILE_BODY.len()),
        SECOND_FILE_PATH => ("added", 1, 0, SECOND_FILE_BODY.len()),
        other => panic!("unknown fixture path: {other}"),
    };
    json!({
        "path": path,
        "status": status,
        "linesAdded": lines_added,
        "linesRemoved": lines_removed,
        "binary": false,
        "sizeBytes": size_bytes,
        "contentType": CONTENT_TYPE,
        "sessionId": session_id,
        "baseSnapshot": snapshot(FROM_SNAPSHOT),
        "snapshot": snapshot(TO_SNAPSHOT)
    })
}

fn expected_metadata(session_id: &str) -> Value {
    expected_metadata_for(session_id, FILE_PATH)
}

fn expected_files(session_id: &str) -> Value {
    json!({
        "items": [
            expected_metadata_for(session_id, SECOND_FILE_PATH),
            expected_metadata(session_id)
        ],
        "total": 2,
        "page": 1,
        "perPage": 50,
        "baseSnapshot": snapshot(FROM_SNAPSHOT),
        "snapshot": snapshot(TO_SNAPSHOT)
    })
}

fn expected_file_diff_with_context(session_id: &str, context_lines: usize) -> Value {
    json!({
        "path": FILE_PATH,
        "status": "modified",
        "diff": fixture_file_diff(FILE_PATH),
        "linesAdded": 1,
        "linesRemoved": 1,
        "binary": false,
        "contextLines": context_lines,
        "sessionId": session_id,
        "baseSnapshot": snapshot(FROM_SNAPSHOT),
        "snapshot": snapshot(TO_SNAPSHOT)
    })
}

fn expected_file_diff(session_id: &str) -> Value {
    expected_file_diff_with_context(session_id, 3)
}

fn with_bearer(request: reqwest::RequestBuilder, bearer: Option<&str>) -> reqwest::RequestBuilder {
    match bearer {
        Some(token) => request.bearer_auth(token),
        None => request,
    }
}

async fn get_json(
    client: &Client,
    url: String,
    bearer: Option<&str>,
    log: &mut TestLog,
) -> Result<Value> {
    let response = with_bearer(client.get(&url), bearer).send().await?;
    let status = response.status();
    let body = response.text().await?;
    log.record(format!("GET {url} status={status} body={body}"));
    if status != StatusCode::OK {
        bail!("GET {url} returned {status}: {body}");
    }
    serde_json::from_str(&body).with_context(|| format!("decode JSON from {url}"))
}

async fn assert_rest_inspection(
    base_url: &str,
    session_id: &str,
    bearer: Option<&str>,
    log: &mut TestLog,
) -> Result<()> {
    let client = Client::new();
    let session_url = format!("{base_url}/api/v1/sessions/{session_id}");

    assert_eq!(
        get_json(&client, format!("{session_url}/diff"), bearer, log).await?,
        expected_diff(session_id)
    );
    assert_eq!(
        get_json(&client, format!("{session_url}/files"), bearer, log).await?,
        expected_files(session_id)
    );
    assert_eq!(
        get_json(
            &client,
            format!("{session_url}/files?snapshotId={TO_SNAPSHOT}&page=1&perPage=1"),
            bearer,
            log,
        )
        .await?,
        json!({
            "items": [expected_metadata_for(session_id, SECOND_FILE_PATH)],
            "total": 2,
            "page": 1,
            "perPage": 1,
            "nextPage": 2,
            "baseSnapshot": snapshot(FROM_SNAPSHOT),
            "snapshot": snapshot(TO_SNAPSHOT)
        })
    );
    assert_eq!(
        get_json(
            &client,
            format!("{session_url}/files?snapshotId={TO_SNAPSHOT}&page=2&perPage=1"),
            bearer,
            log,
        )
        .await?,
        json!({
            "items": [expected_metadata(session_id)],
            "total": 2,
            "page": 2,
            "perPage": 1,
            "baseSnapshot": snapshot(FROM_SNAPSHOT),
            "snapshot": snapshot(TO_SNAPSHOT)
        })
    );
    assert_eq!(
        get_json(
            &client,
            format!("{session_url}/files?status=modified&path=src"),
            bearer,
            log,
        )
        .await?,
        json!({
            "items": [expected_metadata(session_id)],
            "total": 1,
            "page": 1,
            "perPage": 50,
            "baseSnapshot": snapshot(FROM_SNAPSHOT),
            "snapshot": snapshot(TO_SNAPSHOT)
        })
    );
    assert_eq!(
        get_json(
            &client,
            format!("{session_url}/files/{FILE_PATH}"),
            bearer,
            log,
        )
        .await?,
        expected_metadata(session_id)
    );
    assert_eq!(
        get_json(
            &client,
            format!("{session_url}/files/{FILE_PATH}?snapshotId={TO_SNAPSHOT}"),
            bearer,
            log,
        )
        .await?,
        expected_metadata(session_id)
    );
    assert_eq!(
        get_json(
            &client,
            format!("{session_url}/diff/{FILE_PATH}"),
            bearer,
            log,
        )
        .await?,
        expected_file_diff(session_id)
    );
    assert_eq!(
        get_json(
            &client,
            format!("{session_url}/diff/{FILE_PATH}?snapshotId={TO_SNAPSHOT}&context=7"),
            bearer,
            log,
        )
        .await?,
        expected_file_diff_with_context(session_id, 7)
    );

    let content_url = format!("{session_url}/files/content/{FILE_PATH}?snapshotId={TO_SNAPSHOT}");
    let full = with_bearer(client.get(&content_url), bearer).send().await?;
    let full_status = full.status();
    let full_headers = full.headers().clone();
    let full_body = full.bytes().await?;
    log.record(format!(
        "GET {content_url} status={full_status} headers={full_headers:?} body={full_body:?}"
    ));
    assert_eq!(full_status, StatusCode::OK);
    assert_eq!(full_body.as_ref(), FILE_BODY);
    assert_eq!(full_headers[header::CONTENT_TYPE], CONTENT_TYPE);
    assert_eq!(
        full_headers[header::CONTENT_LENGTH],
        FILE_BODY.len().to_string()
    );
    assert_eq!(full_headers[header::ACCEPT_RANGES], "bytes");
    assert_eq!(full_headers["x-ah-session-id"], session_id);
    assert_eq!(full_headers["x-ah-snapshot-id"], TO_SNAPSHOT);
    assert_eq!(full_headers["x-ah-file-path"], FILE_PATH);

    let range_url = format!("{session_url}/files/content/{FILE_PATH}");
    let range = with_bearer(
        client.get(&range_url).header(header::RANGE, "bytes=1-3"),
        bearer,
    )
    .send()
    .await?;
    let range_status = range.status();
    let range_headers = range.headers().clone();
    let range_body = range.bytes().await?;
    log.record(format!(
        "GET range {range_url} status={range_status} headers={range_headers:?} body={range_body:?}"
    ));
    assert_eq!(range_status, StatusCode::PARTIAL_CONTENT);
    assert_eq!(range_body.as_ref(), b"ell");
    assert_eq!(range_headers[header::CONTENT_RANGE], "bytes 1-3/6");
    assert_eq!(range_headers[header::CONTENT_LENGTH], "3");
    assert_eq!(range_headers[header::ACCEPT_RANGES], "bytes");
    assert_eq!(range_headers["x-ah-session-id"], session_id);
    assert_eq!(range_headers["x-ah-snapshot-id"], TO_SNAPSHOT);
    assert_eq!(range_headers["x-ah-file-path"], FILE_PATH);
    Ok(())
}

fn run_ah_json(
    ah_home: &Path,
    cwd: &Path,
    base_url: &str,
    bearer: &str,
    command: &[&str],
    log: &mut TestLog,
) -> Result<Value> {
    let mut args = vec!["--json", "session"];
    args.extend_from_slice(command);
    args.extend_from_slice(&["--remote-server", base_url, "--bearer-token", bearer]);
    let invocation = format!(
        "ah --json session {} --remote-server {base_url} --bearer-token <redacted>",
        command.join(" ")
    );
    let output = Command::new(env!("CARGO_BIN_EXE_ah"))
        .args(&args)
        .env("AH_HOME", ah_home)
        .env("AH_DAEMON_DB_PATH", ah_home.join("daemon.sqlite"))
        .env("HOME", ah_home)
        .env_remove("AH_REMOTE_SERVER")
        .env_remove("AH_REST_BASE_URL")
        .current_dir(cwd)
        .reliable_output()
        .with_context(|| format!("run {invocation}"))?;
    log.record(format!(
        "{invocation} status={} stdout={} stderr={}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    ));
    if !output.status.success() {
        bail!(
            "{invocation} failed with {} (see unique test log)",
            output.status
        );
    }
    serde_json::from_slice(&output.stdout)
        .with_context(|| format!("decode ah JSON for {invocation}"))
}

#[derive(Serialize)]
struct Claims {
    sub: String,
    exp: usize,
    org_id: Option<String>,
    project_id: Option<String>,
    roles: Vec<String>,
}

fn mint_jwt(org_id: &str) -> String {
    encode(
        &Header::default(),
        &Claims {
            sub: format!("user-{org_id}"),
            exp: (chrono::Utc::now() + chrono::Duration::hours(1)).timestamp() as usize,
            org_id: Some(org_id.to_string()),
            project_id: None,
            roles: vec!["owner".to_string()],
        },
        &EncodingKey::from_secret(JWT_SECRET.as_bytes()),
    )
    .expect("encode integration-test JWT")
}

async fn restart_server(config: &ServerConfig) -> Result<RunningServer> {
    let mut config = config.clone();
    config.bind_addr = "127.0.0.1:0".parse()?;
    let deps = DefaultServerDependencies::new_read_only(config).await?;
    let (state, background) = deps.into_state_with_abort_handles();
    start_server(state, background).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn terminal_executor_inspection_survives_teardown_restart_and_cli_access() -> Result<()> {
    let mut log = TestLog::new("production-restart-cli");
    let temp = tempfile::tempdir()?;
    let harness = start_launch_harness(temp.path(), false, false).await?;
    let owner_token = mint_jwt(OWNER_TENANT_ID);
    let attacker_token = mint_jwt(ATTACKER_TENANT_ID);
    let child_session_id =
        launch_terminal_session(&harness.server.base_url, &owner_token, &mut log).await?;

    let persisted_child = harness
        .session_store
        .get_session_for_tenant(&child_session_id, OWNER_TENANT_ID, false)
        .await?;
    log.record(format!(
        "direct child lookup after launch: {:?}",
        persisted_child.as_ref().map(|session| (
            &session.session.id,
            &session.session.org_id,
            &session.session.status
        ))
    ));
    assert!(
        persisted_child.is_some(),
        "terminal VM child must remain tenant-readable after teardown"
    );

    assert_eq!(
        harness.launcher.teardown_count(),
        1,
        "resource teardown must run once"
    );
    assert!(!harness.launcher.active.load(Ordering::SeqCst));
    assert!(!harness.pull_client.available.load(Ordering::SeqCst));
    assert_eq!(
        harness.pull_client.call_count(),
        6,
        "production dispatch plus capture must cross QUIC exactly once per required RPC"
    );
    assert_eq!(harness.pull_client.calls()[0], "execute_agent");
    assert!(harness.router.route_session(&child_session_id).await.is_none());
    assert!(harness.router.route_session(PARENT_SESSION_ID).await.is_none());
    assert!(harness.router.route_tenant_id(&child_session_id).await.is_none());
    assert!(harness.router.route_tenant_id(PARENT_SESSION_ID).await.is_none());

    assert_rest_inspection(
        &harness.server.base_url,
        &child_session_id,
        Some(&owner_token),
        &mut log,
    )
    .await?;
    assert_rest_inspection(
        &harness.server.base_url,
        PARENT_SESSION_ID,
        Some(&owner_token),
        &mut log,
    )
    .await?;
    assert_eq!(
        harness.pull_client.call_count(),
        6,
        "post-teardown reads must not call the unavailable executor"
    );

    let config = harness.config.clone();
    harness.server.stop().await;
    let restarted = restart_server(&config).await?;

    assert_rest_inspection(
        &restarted.base_url,
        &child_session_id,
        Some(&owner_token),
        &mut log,
    )
    .await?;
    assert_rest_inspection(
        &restarted.base_url,
        PARENT_SESSION_ID,
        Some(&owner_token),
        &mut log,
    )
    .await?;

    let mismatched_snapshot_url = format!(
        "{}/api/v1/sessions/{PARENT_SESSION_ID}/files?snapshotId=host-local-snapshot",
        restarted.base_url
    );
    let mismatched_snapshot = Client::new()
        .get(&mismatched_snapshot_url)
        .bearer_auth(&owner_token)
        .send()
        .await?;
    let mismatched_status = mismatched_snapshot.status();
    let mismatched_body = mismatched_snapshot.text().await?;
    log.record(format!(
        "GET {mismatched_snapshot_url} status={mismatched_status} body={mismatched_body}"
    ));
    assert_eq!(mismatched_status, StatusCode::NOT_FOUND);
    assert!(
        !mismatched_body.contains("hello") && !mismatched_body.contains(FROM_SNAPSHOT),
        "a mismatched durable snapshot must not fall through to host-local inspection: {mismatched_body}"
    );

    for session_id in [&child_session_id, PARENT_SESSION_ID] {
        let url = format!("{}/api/v1/sessions/{session_id}/diff", restarted.base_url);
        let response = Client::new().get(&url).bearer_auth(&attacker_token).send().await?;
        let status = response.status();
        let body = response.text().await?;
        log.record(format!(
            "cross-tenant GET {url} status={status} body={body}"
        ));
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert!(!body.contains("hello") && !body.contains(FROM_SNAPSHOT));
    }

    let ah_home = temp.path().join("ah-home");
    fs::create_dir_all(&ah_home)?;
    for session_id in [child_session_id.as_str(), PARENT_SESSION_ID] {
        assert_eq!(
            run_ah_json(
                &ah_home,
                temp.path(),
                &restarted.base_url,
                &owner_token,
                &["files", session_id],
                &mut log,
            )?,
            expected_files(session_id)
        );
        assert_eq!(
            run_ah_json(
                &ah_home,
                temp.path(),
                &restarted.base_url,
                &owner_token,
                &["diff", session_id],
                &mut log,
            )?,
            expected_diff(session_id)
        );
        assert_eq!(
            run_ah_json(
                &ah_home,
                temp.path(),
                &restarted.base_url,
                &owner_token,
                &["diff", session_id, FILE_PATH],
                &mut log,
            )?,
            expected_file_diff(session_id)
        );
        assert_eq!(
            run_ah_json(
                &ah_home,
                temp.path(),
                &restarted.base_url,
                &owner_token,
                &["file", session_id, FILE_PATH],
                &mut log,
            )?,
            json!({
                "sessionId": session_id,
                "path": FILE_PATH,
                "status": 200,
                "contentType": CONTENT_TYPE,
                "sizeBytes": FILE_BODY.len(),
                "text": "hello\n"
            })
        );
    }
    assert_eq!(harness.pull_client.call_count(), 6);
    restarted.stop().await;
    log.complete();
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn malformed_terminal_capture_fails_atomically_but_still_tears_down() -> Result<()> {
    let mut log = TestLog::new("malformed-capture-teardown");
    let temp = tempfile::tempdir()?;
    let harness = start_launch_harness(temp.path(), true, true).await?;
    let owner_token = mint_jwt(OWNER_TENANT_ID);
    let store = DurableSessionInspectionStore::new(
        harness.config.recordings_dir.as_ref().expect("recordings directory"),
    );
    let prior_child = "vm-session-prior-terminal-child";
    let prior_client = FixturePullClient::new(false, false);
    prior_client.bind_session(prior_child.to_string());
    store
        .capture_and_persist(
            OWNER_TENANT_ID,
            prior_child,
            &[PARENT_SESSION_ID.to_string()],
            prior_client,
        )
        .await?;
    assert!(
        store.load(OWNER_TENANT_ID, PARENT_SESSION_ID)?.is_some(),
        "fixture must begin with a prior durable parent binding"
    );

    let base_url = harness.server.base_url.clone();
    let launch_token = owner_token.clone();
    let launch =
        tokio::spawn(async move { request_terminal_session(&base_url, &launch_token).await });
    let execute_started = tokio::time::timeout(
        Duration::from_secs(10),
        harness.pull_client.wait_for_execute_agent(),
    )
    .await;
    if execute_started.is_err() {
        harness.pull_client.release_execute_agent();
    }
    execute_started.context("production dispatch did not send ExecuteAgent over fixture QUIC")?;

    let child_session_id = harness.pull_client.expected_session()?;
    let child_route_before = harness.router.route_session(&child_session_id).await;
    let parent_route_before = harness.router.route_session(PARENT_SESSION_ID).await;
    let child_tenant_before = harness.router.route_tenant_id(&child_session_id).await;
    let parent_tenant_before = harness.router.route_tenant_id(PARENT_SESSION_ID).await;
    let child_load_before = store
        .load(OWNER_TENANT_ID, &child_session_id)
        .map(|bundle| bundle.is_some())
        .map_err(|error| error.to_string());
    let parent_load_before = store
        .load(OWNER_TENANT_ID, PARENT_SESSION_ID)
        .map(|bundle| bundle.is_some())
        .map_err(|error| error.to_string());
    let prior_child_before = store.load(OWNER_TENANT_ID, prior_child)?.is_some();
    let calls_before = harness.pull_client.calls();
    let teardown_before = harness.launcher.teardown_count();

    harness.pull_client.release_execute_agent();
    let (status, body) = tokio::time::timeout(Duration::from_secs(10), launch)
        .await
        .context("terminal launch did not finish after releasing ExecuteAgent")?
        .context("join terminal launch request")??;
    let response_session_id = validate_terminal_launch_response(status, &body, &mut log)?;
    assert_eq!(response_session_id, child_session_id);

    for route in [child_route_before, parent_route_before] {
        match route {
            Some(ExecutorRoute::Executor {
                executor_id,
                executor_session_id,
                ..
            }) => {
                assert_eq!(executor_id, VM_NAME);
                assert_eq!(executor_session_id, child_session_id);
            }
            Some(ExecutorRoute::Local) | None => {
                panic!("production registration must install the live executor binding")
            }
        }
    }
    assert_eq!(child_tenant_before.as_deref(), Some(OWNER_TENANT_ID));
    assert_eq!(parent_tenant_before.as_deref(), Some(OWNER_TENANT_ID));
    assert_eq!(calls_before, ["execute_agent"]);
    assert_eq!(teardown_before, 0);
    let child_registration_error =
        child_load_before.expect_err("live child registration must reserve its durable alias");
    assert!(child_registration_error.contains("did not publish a complete bundle"));
    let parent_registration_error = parent_load_before
        .expect_err("live parent registration must invalidate the prior durable alias");
    assert!(parent_registration_error.contains("did not publish a complete bundle"));
    assert!(
        prior_child_before,
        "live parent rebinding must retain the prior canonical child's bundle"
    );

    assert_eq!(harness.launcher.teardown_count(), 1);
    assert!(!harness.launcher.active.load(Ordering::SeqCst));
    assert!(!harness.pull_client.available.load(Ordering::SeqCst));
    assert!(harness.router.route_session(&child_session_id).await.is_none());
    assert!(harness.router.route_session(PARENT_SESSION_ID).await.is_none());
    let child_error = store
        .load(OWNER_TENANT_ID, &child_session_id)
        .expect_err("malformed capture must leave a fail-closed canonical reservation");
    assert!(child_error.to_string().contains("did not publish a complete bundle"));
    let parent_error = store
        .load(OWNER_TENANT_ID, PARENT_SESSION_ID)
        .expect_err("failed replacement must leave a fail-closed parent reservation");
    assert!(parent_error.to_string().contains("did not publish a complete bundle"));
    assert!(
        store.load(OWNER_TENANT_ID, prior_child)?.is_some(),
        "invalidating a rebound parent alias must retain the prior canonical child"
    );
    log.record(
        "production dispatch reserved and routed child/parent before ExecuteAgent; binding-matched malformed capture remained pending; prior canonical child survived; teardown completed",
    );
    harness.server.stop().await;
    log.complete();
    Ok(())
}
