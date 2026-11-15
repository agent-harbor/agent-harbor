// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// cspell:ignore cloudroute AKIANSP

//! NSP10: a REST task whose selected starting-point artifact is a
//! `cloud-vm-image` reaches the AWS launcher.
//!
//! `e2e_nsp10_rest_cloud_image_route_reaches_the_aws_launcher` runs the
//! production wiring end to end, in one process: the REST server and task
//! executor `DefaultServerDependencies` builds (with the `cloud-vm-image`
//! route's backend slot, as the daemon builds them), the daemon's backend for
//! that route (`ah_cli::agent::cloud_image_task_backend`), the daemon's cloud
//! launcher (`DaemonCloudVmSessionLauncher`) and the operations worker
//! (`drain_once`) driving the real `AwsEc2Orchestrator`. A task is created
//! over HTTP (`POST /api/v1/tasks`) naming an `aws-ec2` cloud image starting
//! point; the test asserts the recorded `RunInstances` request names the
//! artifact's AMI and carries the launch user data (the BI1 bootstrap payload,
//! with the guest's callbacks on the configured public address, the derived
//! server TLS pin and the bootstrap token the server minted), and that the
//! task's session no longer reports the cloud launcher as unavailable: it ran
//! as a child VM session of the task, which the guest never enrolls in here,
//! so the session fails on the enrollment timeout instead.
//!
//! Mocks (`allowed_mocks`): the EC2 endpoint is the in-process recording
//! server (`ah_cloud_vm::mock_http`), because EC2 costs money and cannot run
//! in CI; the request is asserted at the wire, parsed. The daemon's fleet
//! listener certificate is the NSP9 checked-in fixture
//! (`tests/fixtures/nsp9-server-leaf/`), whose pin was computed with openssl
//! when the fixture was made. No guest boots (the AMI does not exist), so the
//! launch ends at the bootstrap token's expiry, shortened to a few seconds.
//!
//! Vacuity guards: exactly one `RunInstances` request is recorded and its
//! `UserData` decodes to a payload carrying the token the server minted; the
//! child session is found by its parent. Falsifying mutation (NSP10 plan):
//! restoring the fail-closed default (`default_cloud_vm_image_launcher`
//! ignoring the backend slot) turns the test red.

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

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
use ah_domain_types::starting_point::{
    StartingPointArchitecture, StartingPointArtifactKind, StartingPointExecutionEnvironment,
    StartingPointExecutionEnvironmentKind,
};
use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild};
use ah_local_db::{
    Database, RecordLayer4BranchStartingPointArtifactParams, StartingPointStore, TenantContext,
};
use ah_rest_api_contract::{
    CreateTaskRequest, CreateTaskResponse, OutputConfig, RepoConfig, RepoMode, RuntimeConfig,
    RuntimeType, SessionStatus,
};
use ah_rest_server::cloud_vm_image_launcher::CloudVmImageBackendSlot;
use ah_rest_server::dependencies::DefaultServerDependencies;
use ah_rest_server::enrollment::EnrollmentService;
use ah_rest_server::enrollment::svid::SvidIssuer;
use ah_rest_server::enrollment::tokens::BootstrapTokenIssuer;
use ah_rest_server::executor_presence::{ExecutorPresenceRegistry, PresenceConfig};
use ah_rest_server::{Server, ServerConfig};

const AMI: &str = "ami-0nsp10cloudroute";
const PUBLIC_ADDRESS: &str = "ah-public.example.net";
/// The bootstrap token's lifetime, which bounds the enrollment wait.
const TOKEN_TTL_SECS: i64 = 8;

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

fn task_request(starting_point_id: &str, workspace: &std::path::Path) -> CreateTaskRequest {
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
        llm_provider: None,
        statistics: None,
        delivery: None,
        output: OutputConfig::default(),
        task_executor: None,
        extras: None,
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
        allowed_tools: None,
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_nsp10_rest_cloud_image_route_reaches_the_aws_launcher() {
    let log = TestLog::new("e2e_nsp10_rest_cloud_image_route_reaches_the_aws_launcher");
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
    let deps =
        DefaultServerDependencies::new_with_cloud_vm_image_backend(config.clone(), slot.clone())
            .await
            .expect("dependencies");
    let (mut state, _abort) = deps.into_state_with_abort_handles();
    let (service, token_issuer) = enrollment_service(Arc::clone(&state.db));
    state.enrollment_service = Some(service);
    state.executor_presence = Arc::new(ExecutorPresenceRegistry::new(
        PresenceConfig::tight_for_tests(),
    ));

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
        if http.get(format!("{base_url}/api/v1/health")).send().await.is_ok() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    // ---- The task.
    let response = http
        .post(format!("{base_url}/api/v1/tasks"))
        .json(&task_request(&starting_point.id, workspace.path()))
        .send()
        .await
        .expect("POST /api/v1/tasks");
    let status = response.status();
    let body = response.text().await.unwrap();
    log.line(format!("create task: {status} {body}"));
    assert!(status.is_success(), "create task: {status} {body}");
    let created: CreateTaskResponse = serde_json::from_str(&body).unwrap();
    assert_eq!(created.session_ids.len(), 1);
    let session_id = created.session_ids[0].clone();

    // ---- The launch reaches EC2.
    let mut runs = Vec::new();
    for _ in 0..600 {
        runs = ec2
            .captured()
            .into_iter()
            .filter(|r| action_of(r).as_deref() == Some("RunInstances"))
            .collect();
        if !runs.is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    for req in ec2.captured() {
        log.line(format!("EC2: {}", String::from_utf8_lossy(&req.body)));
    }
    assert_eq!(runs.len(), 1, "one RunInstances request reached EC2");
    let form: BTreeMap<String, String> =
        url::form_urlencoded::parse(&runs[0].body).into_owned().collect();
    assert_eq!(
        form.get("ImageId").map(String::as_str),
        Some(AMI),
        "the instance boots the artifact's image"
    );
    let user_data = form.get("UserData").expect("RunInstances carries the launch user data");
    let decoded = String::from_utf8(ah_cloud_bootstrap::base64_decode(user_data).unwrap()).unwrap();
    let yaml = decoded.strip_prefix("#cloud-config\n").expect("a cloud-config document");
    let doc: serde_yaml::Value = serde_yaml::from_str(yaml).unwrap();
    let content = doc["write_files"][0]["content"].as_str().expect("bootstrap.json content");
    let payload: BootstrapPayload = serde_json::from_str(content).unwrap();
    log.line(format!("payload enrollment: {:?}", payload.enrollment));
    let vm_name = vm_name_for_session(&session_id);
    assert_eq!(payload.vm_id, vm_name, "the instance is the session's");
    assert_eq!(
        payload.enrollment.server_url,
        format!("http://{PUBLIC_ADDRESS}:{}", addr.port()),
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
    let claims = token_issuer.validate(&token).expect("the server minted the bootstrap token");
    log.line(format!("token claims: {claims:?}"));

    // ---- The route no longer reports the launcher as unavailable: the
    // session ran as a child VM session, which fails when the guest does not
    // enroll before the token expires.
    let mut final_status = None;
    for _ in 0..((TOKEN_TTL_SECS as u64 + 60) * 5) {
        let session = session_store.get_session(&session_id).await.unwrap().unwrap();
        if matches!(
            session.session.status,
            SessionStatus::Failed | SessionStatus::Completed
        ) {
            final_status = Some(session.session.status.clone());
            break;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    let events = session_store.get_session_events(&session_id).await.unwrap();
    let rendered: Vec<String> = events.iter().map(|e| format!("{e:?}")).collect();
    for event in &rendered {
        log.line(format!("event: {event}"));
    }
    assert_eq!(
        final_status,
        Some(SessionStatus::Failed),
        "the session ends when the never-enrolling guest times out"
    );
    let all = rendered.join("\n");
    assert!(
        !all.contains("provider-native image launcher is unavailable"),
        "the route no longer reports the cloud launcher as unavailable"
    );
    // The child VM session the cloud launch recorded names this session as
    // its parent.
    let children: Vec<_> = session_store
        .list_sessions(&Default::default())
        .await
        .unwrap()
        .into_iter()
        .filter(|s| s.parent_session_ids.iter().any(|p| p == &session_id))
        .collect();
    log.line(format!(
        "children: {:?}",
        children.iter().map(|c| (&c.id, &c.status)).collect::<Vec<_>>()
    ));
    assert_eq!(children.len(), 1, "one child VM session ran for the task");

    worker.abort();
    server_task.abort();
}
