// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// cspell:ignore cloudroute AKIANSP

//! NSP10: a REST task whose selected starting-point artifact is a
//! `cloud-vm-image` reaches the AWS launcher, and sends the guest only the
//! session's own LLM provider key (CVA-AREQ2, `specs/Cloud-VM-Adapters.md`).
//!
//! Every test runs the production wiring end to end, in one process: the
//! REST server and task executor `DefaultServerDependencies` builds (with the
//! `cloud-vm-image` route's backend slot, as the daemon builds them), the
//! daemon's backend for that route (`ah_cli::agent::cloud_image_task_backend`),
//! the daemon's cloud launcher (`DaemonCloudVmSessionLauncher`) and the
//! operations worker (`drain_once`) driving the real `AwsEc2Orchestrator`. A
//! task is created over HTTP (`POST /api/v1/tasks`) naming an `aws-ec2` cloud
//! image starting point.
//!
//! - `e2e_nsp10_rest_cloud_image_route_reaches_the_aws_launcher`: the
//!   recorded `RunInstances` request names the artifact's AMI and carries the
//!   launch user data (the BI1 bootstrap payload, with the guest's callbacks
//!   on the configured public address, the derived server TLS pin and the
//!   bootstrap token the server minted), and the task's session no longer
//!   reports the cloud launcher as unavailable: it ran as a child VM session
//!   of the task, which the guest never enrolls in here, so the session fails
//!   on the enrollment timeout instead.
//! - `e2e_nsp10_cloud_route_sends_only_the_session_provider_key`: the test
//!   then plays the guest: it enrolls the instance's executor and answers the
//!   `ExecuteAgent` the server sends it over QUIC, reading the request's raw
//!   bytes off the wire. The session's provider key arrives there, in the
//!   agent's credential environment; it is not in `UserData` (which anything
//!   in the instance can read from the metadata service). No byte of the
//!   operator's own account file, the operator's exported key or the
//!   operator's Extras entitlement token appears in any request EC2 received,
//!   in the decoded user data, or in the `ExecuteAgent` request.
//! - `e2e_nsp10_cloud_route_refuses_credentials_it_cannot_carry_before_boot`: a
//!   Claude session with no LLM provider of its own, and a session whose task
//!   requests Extras, are refused before anything is launched: EC2 receives
//!   no request at all, and the session's events name what is missing.
//!
//! The operator fixture (`operator_fixture`) is what a daemon host holds
//! that a cloud guest must never get: a Claude Code login file under `$HOME`
//! (`.claude/.credentials.json`, the file `ah agent start` projects into a
//! VM it launches for its own operator), an `ANTHROPIC_API_KEY` in the
//! daemon's environment, and the Extras entitlement token
//! (`AH_PLATFORM_TOKEN`, `ah_cli::agent::extensions_entitlement`). Each holds a
//! distinct marker. The process environment is set once, before any runtime
//! starts, and every test in this binary sets the same values.
//!
//! Mocks (`allowed_mocks`): the EC2 endpoint is the in-process recording
//! server (`ah_cloud_vm::mock_http`), because EC2 costs money and cannot run
//! in CI; the requests are asserted at the wire, parsed. The daemon's fleet
//! listener certificate is the NSP9 checked-in fixture
//! (`tests/fixtures/nsp9-server-leaf/`), whose pin was computed with openssl
//! when the fixture was made. No guest boots (the AMI does not exist): where
//! a test needs the guest, it registers the executor in the presence
//! registry and serves the executor side of a real QUIC connection itself,
//! as the enrollment agent would, because booting an instance is exactly what
//! the recording endpoint stands in for.
//!
//! Vacuity guards: exactly one `RunInstances` request is recorded and its
//! `UserData` decodes to a payload carrying the token the server minted; the
//! child session is found by its parent; the markers are present in the
//! operator fixture, and the scan that finds none of them in the launch finds
//! each one when it is planted into a copy of the captured payloads; the
//! refusals are shown to be refusals of this route (the same setup with a
//! session key launches). Falsifying mutations (NSP10 plan): restoring the
//! fail-closed default (`default_cloud_vm_image_launcher` ignoring the backend
//! slot) turns the route test red; shipping the operator's account file in
//! the launch's `credential_files` turns the privacy test red; removing the
//! pre-boot refusal turns the refusal test red.

use std::collections::{BTreeMap, HashMap};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use ah_cli::agent::cloud_callbacks::{CloudCallbackSettings, ServerLeafCertificate};
use ah_cli::agent::cloud_image_task_backend::{
    DaemonCloudImageTaskBackend, DaemonEndpoints, vm_name_for_session,
};
use ah_cli::agent::cloud_vm_session_launcher::{
    CloudOrchestratorResolver, DaemonCloudVmSessionLauncher, LeaseIdentity,
    async_safe_cloud_orchestrator,
};
use ah_cloud_bootstrap::BootstrapPayload;
use ah_cloud_vm::CloudOrchestrator;
use ah_cloud_vm::aws::{AwsCredentials, AwsEc2Config, AwsEc2Orchestrator};
use ah_cloud_vm::mock_http::{CannedResponse, CapturedRequest, Method, MockServer};
use ah_connectivity::install_default_crypto_provider;
use ah_domain_types::starting_point::{
    StartingPointArchitecture, StartingPointArtifactKind, StartingPointExecutionEnvironment,
    StartingPointExecutionEnvironmentKind,
};
use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild};
use ah_executor_control_proto::{
    AgentExitPayload, PullRpcError, PullRpcRequest, PullRpcResponse, write_message,
};
use ah_local_db::{
    Database, RecordLayer4BranchStartingPointArtifactParams, StartingPointStore, TenantContext,
};
use ah_rest_api_contract::{
    CreateTaskRequest, CreateTaskResponse, ExtensionsRequest, LlmProviderConfig, OutputConfig,
    RepoConfig, RepoMode, RuntimeConfig, RuntimeType, SessionEvent, SessionStatus,
};
use ah_rest_server::cloud_vm_image_launcher::CloudVmImageBackendSlot;
use ah_rest_server::dependencies::DefaultServerDependencies;
use ah_rest_server::enrollment::EnrollmentService;
use ah_rest_server::enrollment::svid::SvidIssuer;
use ah_rest_server::enrollment::tokens::BootstrapTokenIssuer;
use ah_rest_server::executor_presence::{ExecutorPresenceRegistry, PresenceConfig};
use ah_rest_server::models::SessionStore;
use ah_rest_server::{Server, ServerConfig};
use quinn::{ClientConfig as QuicClientConfig, Endpoint, ServerConfig as QuicServerConfig};
use rustls::RootCertStore;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};

const AMI: &str = "ami-0nsp10cloudroute";
const PUBLIC_ADDRESS: &str = "ah-public.example.net";
/// The bootstrap token's lifetime, which bounds the enrollment wait.
const TOKEN_TTL_SECS: i64 = 8;

/// The session's own LLM provider key: the one credential a guest may get.
const SESSION_KEY: &str = "sk-ant-nsp10-session-provider-key";
const SESSION_PROVIDER_URL: &str = "https://llm.nsp10.example.test/v1";
/// In the operator's Claude Code login file under `$HOME`.
const OPERATOR_ACCOUNT_FILE_MARKER: &str = "nsp10-operator-account-file-marker";
/// The operator's own exported provider key.
const OPERATOR_ENV_KEY_MARKER: &str = "nsp10-operator-exported-key-marker";
/// The operator's Extras entitlement token (`AH_PLATFORM_TOKEN`).
const EXTRAS_ENTITLEMENT_MARKER: &str = "nsp10-operator-extras-entitlement-marker";

/// A per-test log file (the repository's test guideline): the full trace goes
/// there, and its path and size are printed only when the test fails.
struct TestLog {
    path: PathBuf,
    file: Mutex<std::fs::File>,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("nsp10-test-logs");
        std::fs::create_dir_all(&dir).unwrap();
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = dir.join(format!("{name}-{}-{stamp}.log", std::process::id()));
        let file = Mutex::new(std::fs::File::create(&path).unwrap());
        Self { path, file }
    }

    fn line(&self, text: impl AsRef<str>) {
        use std::io::Write;
        let _ = writeln!(self.file.lock().unwrap(), "{}", text.as_ref());
    }
}

impl Drop for TestLog {
    // The test guideline: on failure, print the log's path and size. The
    // workspace clippy ban on eprintln! is for product code.
    #[allow(clippy::disallowed_methods)]
    fn drop(&mut self) {
        if std::thread::panicking() {
            let size = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
            eprintln!("test log: {} ({size} bytes)", self.path.display());
        }
    }
}

/// What the daemon's host holds that a cloud guest must never get.
struct OperatorFixture {
    /// The operator's Claude Code login file.
    account_file: PathBuf,
}

/// Plant the operator fixture and point the process at it: `$HOME`, the
/// exported provider key and the Extras entitlement token. Called first by
/// every test, before its runtime starts; the values are the same for all.
fn operator_fixture() -> &'static OperatorFixture {
    static FIXTURE: OnceLock<OperatorFixture> = OnceLock::new();
    FIXTURE.get_or_init(|| {
        let home = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
            .join(format!("nsp10-operator-home-{}", std::process::id()));
        let claude = home.join(".claude");
        std::fs::create_dir_all(&claude).unwrap();
        let account_file = claude.join(".credentials.json");
        std::fs::write(
            &account_file,
            format!(
                r#"{{"claudeAiOauth":{{"accessToken":"{OPERATOR_ACCOUNT_FILE_MARKER}","refreshToken":"{OPERATOR_ACCOUNT_FILE_MARKER}-refresh","expiresAt":4102444800000}}}}"#
            ),
        )
        .unwrap();
        std::env::set_var("HOME", &home);
        std::env::set_var("ANTHROPIC_API_KEY", OPERATOR_ENV_KEY_MARKER);
        std::env::set_var("AH_PLATFORM_TOKEN", EXTRAS_ENTITLEMENT_MARKER);
        std::env::set_var("AH_PLATFORM_ORG", "nsp10-operator-org");
        OperatorFixture { account_file }
    })
}

/// Run `test` on a fresh multi-threaded runtime, after the operator fixture.
fn run<F: std::future::Future<Output = ()>>(test: F) {
    operator_fixture();
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(4)
        .enable_all()
        .build()
        .unwrap()
        .block_on(test);
}

fn fixture(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/nsp9-server-leaf")
        .join(name)
}

fn fixture_cert_der() -> Vec<u8> {
    let pem = std::fs::read(fixture("cert.pem")).unwrap();
    let certs: Vec<_> =
        rustls_pemfile::certs(&mut pem.as_slice()).collect::<Result<_, _>>().unwrap();
    certs[0].as_ref().to_vec()
}

fn fixture_pin() -> String {
    std::fs::read_to_string(fixture("leaf-sha256.txt")).unwrap().trim().to_string()
}

fn action_of(req: &CapturedRequest) -> Option<String> {
    url::form_urlencoded::parse(&req.body)
        .find(|(k, _)| k == "Action")
        .map(|(_, v)| v.into_owned())
}

/// The recording EC2 endpoint.
fn start_ec2() -> MockServer {
    let server = MockServer::start();
    server.route(
        Method::Post,
        "/",
        |req: &CapturedRequest| match action_of(req).as_deref() {
            Some("RunInstances") => CannedResponse::ok_xml(
                "<RunInstancesResponse><instancesSet><item><instanceId>i-0nsp10route</instanceId>\
             <instanceState><code>0</code><name>pending</name></instanceState>\
             </item></instancesSet></RunInstancesResponse>",
            ),
            Some("DescribeInstances") => CannedResponse::ok_xml(
                "<DescribeInstancesResponse><reservationSet/></DescribeInstancesResponse>",
            ),
            Some("TerminateInstances") => CannedResponse::ok_xml(
                "<TerminateInstancesResponse><instancesSet/></TerminateInstancesResponse>",
            ),
            other => CannedResponse::err(400, format!("unexpected action {other:?}")),
        },
    );
    server
}

/// The real AWS adapter against `server`, built off the async runtime and
/// wrapped as the daemon wraps it.
async fn aws_against(server: &MockServer) -> Arc<dyn CloudOrchestrator> {
    let endpoint = server.base_url.clone();
    tokio::task::spawn_blocking(move || {
        async_safe_cloud_orchestrator(
            AwsEc2Orchestrator::new(
                AwsCredentials {
                    access_key_id: "AKIANSP10ROUTE".to_string(),
                    secret_access_key: "nsp10-route-secret".to_string(),
                    session_token: None,
                    region: "eu-central-1".to_string(),
                    expiration: None,
                },
                AwsEc2Config {
                    endpoint_override: Some(endpoint),
                    ..AwsEc2Config::default()
                },
            )
            .unwrap(),
        )
    })
    .await
    .unwrap()
}

fn enrollment_service(db: Arc<Database>) -> (EnrollmentService, Arc<BootstrapTokenIssuer>) {
    use ah_rest_server::enrollment::iid::{AwsIidVerifier, GenericIidVerifier};
    let token_issuer = Arc::new(BootstrapTokenIssuer::with_secret_and_ttl_secs(
        b"nsp10-cloud-image-route-issuer-secret".to_vec(),
        TOKEN_TTL_SECS,
    ));
    let service = EnrollmentService {
        token_issuer: token_issuer.clone(),
        svid_issuer: Arc::new(SvidIssuer::new_self_signed_ca("NSP10 Test CA")),
        aws_iid_verifier: Arc::new(AwsIidVerifier::new()),
        gcp_iid_verifier: Arc::new(GenericIidVerifier::new()),
        azure_iid_verifier: Arc::new(GenericIidVerifier::new()),
        oci_iid_verifier: Arc::new(GenericIidVerifier::new()),
        k8s_token_verifier: Arc::new(GenericIidVerifier::new()),
        nomad_workload_verifier: Arc::new(GenericIidVerifier::new()),
        db,
        trust_domain: "ah.local".to_string(),
        svid_lifetime_secs: None,
    };
    (service, token_issuer)
}

/// The session's own LLM provider, with a configured key.
fn session_provider() -> LlmProviderConfig {
    LlmProviderConfig {
        api_style: Default::default(),
        base_url: url::Url::parse(SESSION_PROVIDER_URL).unwrap(),
        api_key: SESSION_KEY.to_string(),
        api_key_is_placeholder: false,
        model: None,
    }
}

fn task_request(
    starting_point_id: &str,
    workspace: &std::path::Path,
    llm_provider: Option<LlmProviderConfig>,
    extras: Option<ExtensionsRequest>,
) -> CreateTaskRequest {
    CreateTaskRequest {
        execution_profile: None,
        budget: None,
        org_id: None,
        project_id: Some("nsp10-cloud-image-route".to_string()),
        prompt: "echo nsp10-cloud-image-route".to_string(),
        repo: RepoConfig {
            mode: RepoMode::Git,
            url: Some(url::Url::parse("https://example.test/nsp10-cloud-image.git").unwrap()),
            branch: Some("main".to_string()),
            commit: Some("nsp10-cloud-image-commit".to_string()),
        },
        runtime: RuntimeConfig {
            runtime_type: RuntimeType::Local,
            devcontainer_path: None,
            resources: None,
        },
        workspace: None,
        workspace_path: Some(workspace.to_string_lossy().to_string()),
        working_copy_mode: Some("in_place".to_string()),
        sandbox: None,
        secret_shielding: None,
        sudo: None,
        agents: vec![AgentChoice {
            agent: AgentSoftwareBuild {
                software: AgentSoftware::Claude,
                version: "latest".to_string(),
            },
            model: "default".to_string(),
            count: 1,
            settings: HashMap::new(),
            display_name: None,
            acp_stdio_launch_command: None,
            tier: None,
        }],
        llm_provider,
        statistics: None,
        delivery: None,
        output: OutputConfig::default(),
        task_executor: None,
        extensions: extras,
        manager: None,
        labels: HashMap::new(),
        webhooks: Vec::new(),
        from_snapshot: Some(starting_point_id.to_string()),
        context_files: None,
        task_context_files: None,
        fleet: None,
        with_desktop: None,
        allow_desktop_sharing: false,
        parent_session_id: None,
        requires: Vec::new(),
        origin: None,
        sub_session_launch: None,
        priority: None,
        origin_front_end: None,
        allowed_tools: None,
        completion_criteria: None,
    }
}

/// The daemon's REST server, task executor, cloud launcher and operations
/// worker over the recording EC2 endpoint, with a cloud image starting point.
struct Route {
    ec2: MockServer,
    addr: SocketAddr,
    base_url: String,
    http: reqwest::Client,
    session_store: Arc<dyn SessionStore>,
    presence: Arc<ExecutorPresenceRegistry>,
    token_issuer: Arc<BootstrapTokenIssuer>,
    starting_point_id: String,
    workspace: tempfile::TempDir,
    _scratch: tempfile::TempDir,
    worker: tokio::task::JoinHandle<()>,
    server_task: tokio::task::JoinHandle<()>,
}

impl Drop for Route {
    fn drop(&mut self) {
        self.worker.abort();
        self.server_task.abort();
    }
}

impl Route {
    async fn start(log: &TestLog) -> Self {
        let scratch = tempfile::tempdir().unwrap();
        let workspace = tempfile::tempdir().unwrap();

        // ---- The REST server and task executor, wired as the daemon wires them.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        drop(listener);
        let config = ServerConfig {
            bind_addr: addr,
            database_path: scratch.path().join("ah.db").to_string_lossy().to_string(),
            ..Default::default()
        };
        let slot = CloudVmImageBackendSlot::new();
        let deps = DefaultServerDependencies::new_with_cloud_vm_image_backend(
            config.clone(),
            slot.clone(),
        )
        .await
        .expect("dependencies");
        let (mut state, _abort) = deps.into_state_with_abort_handles();
        let (service, token_issuer) = enrollment_service(Arc::clone(&state.db));
        state.enrollment_service = Some(service);
        let presence = Arc::new(ExecutorPresenceRegistry::new(
            PresenceConfig::tight_for_tests(),
        ));
        state.executor_presence = presence.clone();

        // ---- The daemon's cloud launcher over the real AWS adapter.
        let ec2 = start_ec2();
        let aws = aws_against(&ec2).await;
        let lease_db = Database::open_in_memory().await.unwrap();
        let lease_pool = lease_db.pool().clone();
        let leaf = ServerLeafCertificate::default();
        leaf.set(Some(fixture_cert_der()));
        let resolver_aws = aws.clone();
        let resolver: CloudOrchestratorResolver = Arc::new(move |_id| Ok(resolver_aws.clone()));
        state.vm_session_launcher = DaemonCloudVmSessionLauncher::with_settings(
            lease_pool.clone(),
            LeaseIdentity {
                deployment_id: "deploy-nsp10".to_string(),
                org_id: ah_local_db::DEFAULT_TENANT_ID.to_string(),
                team_id: "default".to_string(),
                region: Some("eu-central-1".to_string()),
                tenant_trust: ah_cli::agent::session_isolation::TenantTrust::MutuallyUntrusted,
            },
            CloudCallbackSettings {
                public_address: Some(PUBLIC_ADDRESS.to_string()),
                server_leaf: leaf,
            },
            resolver,
        );
        // The operations worker, as the daemon runs it.
        let worker_pool = lease_pool.clone();
        let worker = tokio::spawn(async move {
            let _lease_db = lease_db;
            let mut orchestrators: BTreeMap<String, Arc<dyn CloudOrchestrator>> = BTreeMap::new();
            orchestrators.insert("aws-ec2".to_string(), aws);
            loop {
                ah_cli::agent::operations_worker::drain_once(
                    &worker_pool,
                    &orchestrators,
                    "node-nsp10",
                    "deploy-nsp10",
                )
                .await;
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
        });

        // ---- The backend the daemon installs for the route.
        slot.install(DaemonCloudImageTaskBackend::new(
            state.clone(),
            DaemonEndpoints::Fixed {
                rest_url: format!("http://{addr}"),
                fleet_url: Some("https://127.0.0.1:4433".to_string()),
            },
        ));

        // ---- A cloud image starting point.
        let tenant = TenantContext::default();
        let starting_point = StartingPointStore::new(state.db.pool(), &tenant)
            .record_layer4_branch_starting_point_artifact(
                &RecordLayer4BranchStartingPointArtifactParams {
                    repo_url: "https://example.test/nsp10-cloud-image.git".to_string(),
                    resolved_source_commit: "nsp10-cloud-image-commit".to_string(),
                    source_ref: Some("refs/heads/main".to_string()),
                    recipe_cache_key: "nsp10-cloud-image-recipe".to_string(),
                    recipe_name: "nsp10-cloud-image".to_string(),
                    mode: "clean".to_string(),
                    parent_artifact_identity: "nsp10-cloud-image-parent".to_string(),
                    artifact_kind: StartingPointArtifactKind::CloudVmImage,
                    provider: "aws-ec2".to_string(),
                    provider_reference: AMI.to_string(),
                    provider_metadata: BTreeMap::new(),
                    execution_environment: StartingPointExecutionEnvironment {
                        kind: StartingPointExecutionEnvironmentKind::CloudVm,
                        name: "aws-ec2".to_string(),
                    },
                    architecture: StartingPointArchitecture::current(),
                    size_bytes: 8 << 30,
                    actual_size_bytes: None,
                    logical_size_bytes: None,
                    build_duration: Duration::from_secs(1),
                    created_at: chrono::Utc::now(),
                },
            )
            .await
            .expect("record the cloud image starting point");
        log.line(format!(
            "starting point {} artifact {:?}",
            starting_point.id, starting_point.artifact_identity
        ));

        let session_store = Arc::clone(&state.session_store);
        let server = Server::with_state(config, state).await.expect("server");
        let server_task = tokio::spawn(async move {
            let _ = server.run().await;
        });
        let base_url = format!("http://{addr}");
        let http = reqwest::Client::new();
        for _ in 0..200 {
            if http.get(format!("{base_url}/api/v1/healthz")).send().await.is_ok() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        Self {
            ec2,
            addr,
            base_url,
            http,
            session_store,
            presence,
            token_issuer,
            starting_point_id: starting_point.id,
            workspace,
            _scratch: scratch,
            worker,
            server_task,
        }
    }

    /// Create the task; its one session's id.
    async fn create_task(
        &self,
        log: &TestLog,
        llm_provider: Option<LlmProviderConfig>,
        extras: Option<ExtensionsRequest>,
    ) -> String {
        let response = self
            .http
            .post(format!("{}/api/v1/tasks", self.base_url))
            .json(&task_request(
                &self.starting_point_id,
                self.workspace.path(),
                llm_provider,
                extras,
            ))
            .send()
            .await
            .expect("POST /api/v1/tasks");
        let status = response.status();
        let body = response.text().await.unwrap();
        log.line(format!("create task: {status} {body}"));
        assert!(status.is_success(), "create task: {status} {body}");
        let created: CreateTaskResponse = serde_json::from_str(&body).unwrap();
        assert_eq!(created.session_ids.len(), 1);
        created.session_ids[0].clone()
    }

    fn run_instances(&self) -> Vec<CapturedRequest> {
        self.ec2
            .captured()
            .into_iter()
            .filter(|r| action_of(r).as_deref() == Some("RunInstances"))
            .collect()
    }

    /// Wait (up to 60 s) for the launch to reach EC2.
    async fn wait_run_instances(&self) -> Vec<CapturedRequest> {
        for _ in 0..600 {
            let runs = self.run_instances();
            if !runs.is_empty() {
                return runs;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        Vec::new()
    }

    /// Wait for the session to end; its final status and rendered events.
    async fn wait_end(
        &self,
        log: &TestLog,
        session_id: &str,
        secs: u64,
    ) -> (Option<SessionStatus>, String) {
        let mut final_status = None;
        for _ in 0..(secs * 5) {
            let session = self.session_store.get_session(session_id).await.unwrap().unwrap();
            if matches!(
                session.session.status,
                SessionStatus::Failed | SessionStatus::Completed
            ) {
                final_status = Some(session.session.status.clone());
                break;
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        let events = self.session_store.get_session_events(session_id).await.unwrap();
        // A log event's message is bytes on the wire; render it as text.
        let rendered: Vec<String> = events
            .iter()
            .map(|e| match e {
                SessionEvent::Log(log) => {
                    format!(
                        "log {:?}: {}",
                        log.level,
                        String::from_utf8_lossy(&log.message)
                    )
                }
                other => format!("{other:?}"),
            })
            .collect();
        for event in &rendered {
            log.line(format!("event: {event}"));
        }
        (final_status, rendered.join("\n"))
    }

    /// The child VM sessions whose parent is `session_id`.
    async fn children(&self, session_id: &str) -> Vec<String> {
        self.session_store
            .list_sessions(&Default::default())
            .await
            .unwrap()
            .into_iter()
            .filter(|s| s.parent_session_ids.iter().any(|p| p == session_id))
            .map(|s| s.id)
            .collect()
    }
}

/// The parsed form of a `RunInstances` request, and its decoded user data.
fn parse_run(log: &TestLog, run: &CapturedRequest) -> (BTreeMap<String, String>, String) {
    let form: BTreeMap<String, String> =
        url::form_urlencoded::parse(&run.body).into_owned().collect();
    let user_data = form.get("UserData").expect("RunInstances carries the launch user data");
    let decoded = String::from_utf8(ah_cloud_bootstrap::base64_decode(user_data).unwrap()).unwrap();
    log.line(format!("decoded user data: {decoded}"));
    (form, decoded)
}

/// The BI1 payload in decoded user data.
fn bootstrap_payload(decoded: &str) -> BootstrapPayload {
    let yaml = decoded.strip_prefix("#cloud-config\n").expect("a cloud-config document");
    let doc: serde_yaml::Value = serde_yaml::from_str(yaml).unwrap();
    let content = doc["write_files"][0]["content"].as_str().expect("bootstrap.json content");
    serde_json::from_str(content).unwrap()
}

/// The operator-held markers found in `haystacks`, each with where: in the
/// bytes as they are, and in every base64 run they contain, decoded (a file
/// or payload may travel base64-encoded, as the user data does).
fn operator_markers_in(haystacks: &[(&str, &[u8])]) -> Vec<String> {
    use base64::Engine as _;
    let mut found = Vec::new();
    for marker in [
        OPERATOR_ACCOUNT_FILE_MARKER,
        OPERATOR_ENV_KEY_MARKER,
        EXTRAS_ENTITLEMENT_MARKER,
    ] {
        for (name, bytes) in haystacks {
            let text = String::from_utf8_lossy(bytes);
            let mut views = vec![text.to_string()];
            for run in text.split(|c: char| !(c.is_ascii_alphanumeric() || "+/=".contains(c))) {
                if run.len() < 24 {
                    continue;
                }
                let unpadded = run.trim_end_matches('=');
                let padded = format!("{unpadded}{}", "=".repeat((4 - unpadded.len() % 4) % 4));
                if let Ok(decoded) = base64::engine::general_purpose::STANDARD.decode(&padded) {
                    views.push(String::from_utf8_lossy(&decoded).to_string());
                }
            }
            if views.iter().any(|view| view.contains(marker)) {
                found.push(format!("{marker} in {name}"));
            }
        }
    }
    found
}

/// The executor side of a QUIC connection, served by the test in place of
/// the guest's enrollment agent: it records every request's raw bytes as
/// they arrived and answers `ExecuteAgent` with a zero exit.
struct FakeGuest {
    received: Arc<Mutex<Vec<Vec<u8>>>>,
    _executor_endpoint: Endpoint,
    _host_endpoint: Endpoint,
    _responder: tokio::task::JoinHandle<()>,
}

impl FakeGuest {
    /// Enroll as `vm_name` and serve its pull RPCs.
    async fn enroll(presence: &ExecutorPresenceRegistry, vm_name: &str) -> Self {
        install_default_crypto_provider();
        let rcgen::CertifiedKey { cert, key_pair } =
            rcgen::generate_simple_self_signed(vec!["nsp10-guest.test".to_string()]).unwrap();
        let cert_der: CertificateDer<'static> = cert.der().clone();
        let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key_pair.serialize_der()));
        let mut server_crypto = rustls::ServerConfig::builder()
            .with_no_client_auth()
            .with_single_cert(vec![cert_der.clone()], key)
            .unwrap();
        server_crypto.alpn_protocols = vec![b"hq-29".to_vec()];
        let executor_endpoint = Endpoint::server(
            QuicServerConfig::with_crypto(Arc::new(
                quinn::crypto::rustls::QuicServerConfig::try_from(server_crypto).unwrap(),
            )),
            "127.0.0.1:0".parse().unwrap(),
        )
        .unwrap();
        let mut roots = RootCertStore::empty();
        roots.add(cert_der).unwrap();
        let mut client_crypto = rustls::ClientConfig::builder()
            .with_root_certificates(roots)
            .with_no_client_auth();
        client_crypto.alpn_protocols = vec![b"hq-29".to_vec()];
        let mut host_endpoint = Endpoint::client("127.0.0.1:0".parse().unwrap()).unwrap();
        host_endpoint.set_default_client_config(QuicClientConfig::new(Arc::new(
            quinn::crypto::rustls::QuicClientConfig::try_from(client_crypto).unwrap(),
        )));
        let connecting = host_endpoint
            .connect(executor_endpoint.local_addr().unwrap(), "nsp10-guest.test")
            .unwrap();
        let accept = async { executor_endpoint.accept().await.unwrap().await.unwrap() };
        let (host_connection, executor_connection) =
            tokio::join!(async { connecting.await.unwrap() }, accept);

        let received = Arc::new(Mutex::new(Vec::new()));
        let recorded = received.clone();
        let responder = tokio::spawn(async move {
            while let Ok((mut send, mut recv)) = executor_connection.accept_bi().await {
                // The wire format: a 4-byte little-endian length, then JSON
                // (`ah_executor_control_proto::read_message`).
                let mut len = [0u8; 4];
                if recv.read_exact(&mut len).await.is_err() {
                    return;
                }
                let mut bytes = vec![0u8; u32::from_le_bytes(len) as usize];
                if recv.read_exact(&mut bytes).await.is_err() {
                    return;
                }
                recorded.lock().unwrap().push(bytes.clone());
                let response = match serde_json::from_slice::<PullRpcRequest>(&bytes) {
                    Ok(PullRpcRequest::ExecuteAgent { .. }) => {
                        PullRpcResponse::AgentExited(AgentExitPayload {
                            exit_code: 0,
                            stdout: "nsp10 guest agent ran\n".to_string(),
                            stderr: String::new(),
                            output_files: Vec::new(),
                        })
                    }
                    Ok(other) => PullRpcResponse::Error(PullRpcError::internal(format!(
                        "the NSP10 fake guest serves only ExecuteAgent, not {}",
                        other.method_name()
                    ))),
                    Err(error) => PullRpcResponse::Error(PullRpcError::internal(format!(
                        "undecodable request: {error}"
                    ))),
                };
                let _ = write_message(&mut send, &response).await;
                let _ = send.finish();
            }
        });
        presence
            .set_authorized_connection(vm_name, ah_local_db::DEFAULT_TENANT_ID, host_connection)
            .await;
        presence.register(vm_name, vm_name, Instant::now()).await;
        Self {
            received,
            _executor_endpoint: executor_endpoint,
            _host_endpoint: host_endpoint,
            _responder: responder,
        }
    }

    fn received(&self) -> Vec<Vec<u8>> {
        self.received.lock().unwrap().clone()
    }
}

#[test]
fn e2e_nsp10_rest_cloud_image_route_reaches_the_aws_launcher() {
    run(async {
        let log = TestLog::new("e2e_nsp10_rest_cloud_image_route_reaches_the_aws_launcher");
        let route = Route::start(&log).await;
        let session_id = route.create_task(&log, Some(session_provider()), None).await;

        // ---- The launch reaches EC2.
        let runs = route.wait_run_instances().await;
        for req in route.ec2.captured() {
            log.line(format!("EC2: {}", String::from_utf8_lossy(&req.body)));
        }
        assert_eq!(runs.len(), 1, "one RunInstances request reached EC2");
        let (form, decoded) = parse_run(&log, &runs[0]);
        assert_eq!(
            form.get("ImageId").map(String::as_str),
            Some(AMI),
            "the instance boots the artifact's image"
        );
        // Size guard (Cloud-VM-Bootstrap-Wire.md §3, operator decision of
        // 2026-11-16): AWS launches are in band only, so the real route's
        // rendered cloud-config must stay within the 8 KiB in-band limit.
        // The headroom is logged so its trend is visible.
        let limit = ah_cloud_bootstrap::AWS_MAX_IN_BAND_USER_DATA_BYTES as usize;
        log.line(format!(
            "user data: {} bytes rendered, {} base64; in-band limit {limit}, headroom {}",
            decoded.len(),
            form["UserData"].len(),
            limit.saturating_sub(decoded.len())
        ));
        assert!(
            decoded.len() <= limit,
            "the route's rendered user data ({} bytes) fits the AWS in-band limit ({limit})",
            decoded.len()
        );
        let payload = bootstrap_payload(&decoded);
        log.line(format!("payload enrollment: {:?}", payload.enrollment));
        let vm_name = vm_name_for_session(&session_id);
        assert_eq!(payload.vm_id, vm_name, "the instance is the session's");
        assert_eq!(
            payload.enrollment.server_url,
            format!("http://{PUBLIC_ADDRESS}:{}", route.addr.port()),
            "the guest calls back on the public address"
        );
        assert_eq!(
            payload.enrollment.fleet_url.as_deref(),
            Some(format!("https://{PUBLIC_ADDRESS}:4433").as_str())
        );
        assert_eq!(payload.enrollment.server_tls_pin_sha256, fixture_pin());
        let token = payload
            .enrollment
            .token
            .clone()
            .expect("the payload carries the bootstrap token");
        let claims = route
            .token_issuer
            .validate(&token)
            .expect("the server minted the bootstrap token");
        log.line(format!("token claims: {claims:?}"));

        // ---- The route no longer reports the launcher as unavailable: the
        // session ran as a child VM session, which fails when the guest does
        // not enroll before the token expires.
        let (final_status, all) =
            route.wait_end(&log, &session_id, TOKEN_TTL_SECS as u64 + 60).await;
        assert_eq!(
            final_status,
            Some(SessionStatus::Failed),
            "the session ends when the never-enrolling guest times out"
        );
        assert!(
            !all.contains("provider-native image launcher is unavailable"),
            "the route no longer reports the cloud launcher as unavailable"
        );
        assert!(
            all.contains(&format!("the cloud launch of image `{AMI}` (aws-ec2)")),
            "the session records why the launch ended: {all}"
        );
        // The child VM session the cloud launch recorded names this session
        // as its parent.
        let children = route.children(&session_id).await;
        log.line(format!("children: {children:?}"));
        assert_eq!(children.len(), 1, "one child VM session ran for the task");
    });
}

#[test]
fn e2e_nsp10_cloud_route_sends_only_the_session_provider_key() {
    run(async {
        let log = TestLog::new("e2e_nsp10_cloud_route_sends_only_the_session_provider_key");
        let operator = operator_fixture();
        // Vacuity guard: the operator really holds each marker, where a
        // launcher that gathered the operator's credentials would find it.
        let account = std::fs::read_to_string(&operator.account_file).unwrap();
        assert!(account.contains(OPERATOR_ACCOUNT_FILE_MARKER));
        assert_eq!(
            std::env::var("ANTHROPIC_API_KEY").as_deref(),
            Ok(OPERATOR_ENV_KEY_MARKER)
        );
        assert_eq!(
            std::env::var("AH_PLATFORM_TOKEN").as_deref(),
            Ok(EXTRAS_ENTITLEMENT_MARKER)
        );
        assert_eq!(
            std::env::var("HOME").map(PathBuf::from).unwrap(),
            operator.account_file.parent().unwrap().parent().unwrap()
        );

        let route = Route::start(&log).await;
        let session_id = route.create_task(&log, Some(session_provider()), None).await;
        let runs = route.wait_run_instances().await;
        assert_eq!(runs.len(), 1, "one RunInstances request reached EC2");
        let (_form, decoded) = parse_run(&log, &runs[0]);
        let vm_name = vm_name_for_session(&session_id);
        assert_eq!(bootstrap_payload(&decoded).vm_id, vm_name);

        // ---- The guest enrolls; the server sends it the agent's run.
        let guest = FakeGuest::enroll(&route.presence, &vm_name).await;
        let (final_status, all) = route.wait_end(&log, &session_id, 60).await;
        let received = guest.received();
        for bytes in &received {
            log.line(format!("guest received: {} bytes", bytes.len()));
        }
        let execute: Vec<&Vec<u8>> = received
            .iter()
            .filter(|bytes| {
                matches!(
                    serde_json::from_slice::<PullRpcRequest>(bytes),
                    Ok(PullRpcRequest::ExecuteAgent { .. })
                )
            })
            .collect();
        assert_eq!(
            execute.len(),
            1,
            "the guest received the agent's run once; events: {all}"
        );
        // ---- No operator-held byte anywhere in the launch.
        let ec2_bodies: Vec<Vec<u8>> = route.ec2.captured().into_iter().map(|r| r.body).collect();
        let mut haystacks: Vec<(&str, &[u8])> =
            ec2_bodies.iter().map(|b| ("an EC2 request", b.as_slice())).collect();
        haystacks.push(("the decoded user data", decoded.as_bytes()));
        for bytes in &received {
            haystacks.push(("a request the guest received", bytes.as_slice()));
        }
        let found = operator_markers_in(&haystacks);
        assert!(
            found.is_empty(),
            "operator-held credentials reached the cloud launch: {found:?}"
        );
        let PullRpcRequest::ExecuteAgent {
            agent,
            prompt,
            credential_files,
            credential_env,
            credential_reference,
            credential_projection,
            ..
        } = serde_json::from_slice::<PullRpcRequest>(execute[0]).unwrap()
        else {
            unreachable!()
        };
        assert_eq!(agent, "claude");
        assert_eq!(prompt.as_deref(), Some("echo nsp10-cloud-image-route"));
        let env: BTreeMap<String, String> =
            credential_env.into_iter().map(|e| (e.name, e.value)).collect();
        log.line(format!(
            "credential env names: {:?}",
            env.keys().collect::<Vec<_>>()
        ));
        assert_eq!(
            env.get("ANTHROPIC_API_KEY").map(String::as_str),
            Some(SESSION_KEY),
            "the session's provider key arrives, in the agent's variable"
        );
        assert_eq!(
            env.get("ANTHROPIC_BASE_URL").map(String::as_str),
            Some("https://llm.nsp10.example.test"),
            "with the session's provider endpoint"
        );
        assert!(
            env.values().all(|value| value == SESSION_KEY || !value.contains("sk-")),
            "no other key: {:?}",
            env.keys().collect::<Vec<_>>()
        );
        assert!(
            credential_files.is_empty(),
            "no credential file is sent: {:?}",
            credential_files.iter().map(|f| &f.relative_path).collect::<Vec<_>>()
        );
        assert!(credential_reference.is_none() && credential_projection.is_none());
        assert_eq!(
            final_status,
            Some(SessionStatus::Completed),
            "the session takes the guest's zero exit; events: {all}"
        );

        // The session key is not in the user data or any EC2 request either:
        // it rides the enrolled guest's TLS stream only.
        assert!(
            !decoded.contains(SESSION_KEY)
                && ec2_bodies.iter().all(|b| !String::from_utf8_lossy(b).contains(SESSION_KEY)),
            "the session key is never in UserData"
        );
        // Vacuity guard: the same scan finds each marker planted into a copy
        // of what the guest received, raw and base64-encoded.
        for (marker, plant) in [
            (OPERATOR_ACCOUNT_FILE_MARKER, account.clone()),
            (OPERATOR_ENV_KEY_MARKER, OPERATOR_ENV_KEY_MARKER.to_string()),
            (
                EXTRAS_ENTITLEMENT_MARKER,
                EXTRAS_ENTITLEMENT_MARKER.to_string(),
            ),
        ] {
            let mut planted = execute[0].clone();
            planted.extend_from_slice(plant.as_bytes());
            assert_eq!(
                operator_markers_in(&[("planted", planted.as_slice())]),
                vec![format!("{marker} in planted")],
            );
            let planted = format!(
                "{decoded} {}",
                ah_cloud_bootstrap::base64_encode(format!("x{plant}").as_bytes())
            );
            assert_eq!(
                operator_markers_in(&[("planted", planted.as_bytes())]),
                vec![format!("{marker} in planted")],
                "the scan finds {marker} base64-encoded"
            );
        }
    });
}

#[test]
fn e2e_nsp10_cloud_route_refuses_credentials_it_cannot_carry_before_boot() {
    run(async {
        let log =
            TestLog::new("e2e_nsp10_cloud_route_refuses_credentials_it_cannot_carry_before_boot");
        let route = Route::start(&log).await;

        // A Claude session with no LLM provider of its own: the only
        // credentials around are the operator's, which are never sent.
        let session_id = route.create_task(&log, None, None).await;
        let (final_status, all) = route.wait_end(&log, &session_id, 30).await;
        assert!(
            route.run_instances().is_empty(),
            "the refused session launched nothing; events: {all}"
        );
        assert_eq!(final_status, Some(SessionStatus::Failed), "events: {all}");
        for expected in [
            "before anything is booted",
            "agent `claude` needs an LLM credential",
            "names no LLM provider",
        ] {
            assert!(
                all.contains(expected),
                "the refusal names `{expected}`: {all}"
            );
        }

        // A task that requests Extras.
        let extras = ExtensionsRequest {
            without: vec!["nsp10-extra".to_string()],
            ..ExtensionsRequest::default()
        };
        let extras_session = route.create_task(&log, Some(session_provider()), Some(extras)).await;
        let (final_status, all) = route.wait_end(&log, &extras_session, 30).await;
        assert_eq!(final_status, Some(SessionStatus::Failed), "events: {all}");
        assert!(
            all.contains("the task requests Extras"),
            "the refusal names the Extras: {all}"
        );

        // Nothing was launched, or asked of EC2 at all.
        let captured = route.ec2.captured();
        for req in &captured {
            log.line(format!("EC2: {}", String::from_utf8_lossy(&req.body)));
        }
        assert!(
            route.run_instances().is_empty(),
            "zero RunInstances requests"
        );
        assert!(captured.is_empty(), "EC2 received nothing");
        assert!(route.children(&session_id).await.is_empty());
        assert!(route.children(&extras_session).await.is_empty());

        // Vacuity guard: on the same route, a session with its own key
        // launches, so the refusals above are this route's, not a broken
        // setup's.
        let launched = route.create_task(&log, Some(session_provider()), None).await;
        assert_eq!(
            route.wait_run_instances().await.len(),
            1,
            "a keyed session launches"
        );
        let _ = launched;
    });
}
