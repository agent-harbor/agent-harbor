// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! AWP2 (AWC-AREQ5 L5; the manager's decisions of 2026-12-04): a session's
//! lifetime deadline is clamped where it is decided, so every place that
//! reports it agrees with the deadline the AWS instance really has.
//!
//! `rest_launch_reports_the_clamped_deadline_everywhere`: `POST
//! /api/v1/vm-sessions/launch` (`aws-ec2`) on a server whose maximum session
//! lifetime is the default 24 hours, through the daemon's real cloud launcher
//! (`DaemonCloudVmSessionLauncher`) over an AWS adapter that mints contract
//! sessions, with the operations worker (`drain_once`) running the create.
//! The launch proceeds, and the launch response's `session_deadline_unix`,
//! the token the guest receives (`session_deadline`), the instance lease's
//! `expires_at` and the `ah:deadline` tag of every resource of the
//! `RunInstances` are one value: the launch plus `limits.max_deadline`
//! (4 hours), not plus 24 hours.
//!
//! Vacuity guard: the recorded `RunInstances` is present with its three
//! tagged resource types, the lease row exists, and the token decodes from
//! the instance's `UserData` and validates against the server's issuer.
//! Negative control: the same launch over an AWS adapter on fixed
//! credentials (the legacy chain, whose launcher reports no limit) keeps the
//! 24-hour lifetime in the response, the token and the lease, and tags
//! nothing of the contract's.
//!
//! Falsifying mutation (performed by hand, recorded in the milestone file):
//! dropping the handler's clamp (`spec.session_deadline_unix` left at the
//! lifetime) turns the test red: the response, the token and the lease say
//! 24 hours while the tag says 4.
//!
//! Mocks (`allowed_mocks`): STS and EC2 are in-process recording endpoints
//! (`ah_cloud_vm::mock_http`), because AWS has no local mode and EC2 costs
//! money. The guest never enrolls (no VM boots), so the launch answers
//! `timeout` after its enrollment window; the deadline is decided and
//! reported before that. The daemon's fleet certificate is the NSP9 fixture
//! (`tests/fixtures/nsp9-server-leaf/`). Everything else (the REST handler,
//! the launcher, the lease store, the worker, the adapter and its session
//! minting) is the production code.

use std::collections::BTreeMap;
use std::fs::File;
use std::io::Write as _;
use std::net::TcpListener;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ah_cli::agent::cloud_callbacks::{CloudCallbackSettings, ServerLeafCertificate};
use ah_cli::agent::cloud_vm_session_launcher::{
    CloudOrchestratorResolver, DaemonCloudVmSessionLauncher, LeaseIdentity,
    async_safe_cloud_orchestrator,
};
use ah_cloud_bootstrap::BootstrapPayload;
use ah_cloud_vm::CloudOrchestrator;
use ah_cloud_vm::aws::{AwsCredentials, AwsEc2Config, AwsEc2Orchestrator, AwsEnvironment};
use ah_cloud_vm::aws_session::{
    AwsCredentialConfig, AwsCredentialSource, CredentialSelection, WebIdentityConfig,
};
use ah_cloud_vm::mock_http::{CannedResponse, CapturedRequest, Method, MockServer};
use ah_local_db::{AnyPool, Database, LeaseStore};
use ah_rest_server::enrollment::svid::SvidIssuer;
use ah_rest_server::enrollment::tokens::BootstrapTokenIssuer;
use ah_rest_server::enrollment::{DEFAULT_BOOTSTRAP_TOKEN_TTL_SECS, EnrollmentService};
use ah_rest_server::{Server, ServerConfig, mock_dependencies::MockServerDependencies};

const ISSUER_SECRET: &[u8] = b"awp2-session-deadline-clamp-issuer-secret";
const DEPLOYMENT: &str = "deploy-awp2";

/// A per-test log file: the full trace goes there, and its path and size are
/// printed only when the test fails.
struct TestLog {
    path: PathBuf,
    file: Mutex<File>,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("awp2-test-logs");
        std::fs::create_dir_all(&dir).unwrap();
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = dir.join(format!("{name}-{}-{stamp}.log", std::process::id()));
        let file = Mutex::new(File::create(&path).unwrap());
        Self { path, file }
    }

    fn line(&self, text: impl AsRef<str>) {
        let _ = writeln!(self.file.lock().unwrap(), "{}", text.as_ref());
    }
}

impl Drop for TestLog {
    #[allow(clippy::disallowed_methods)]
    fn drop(&mut self) {
        if std::thread::panicking() {
            let size = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
            eprintln!("test log: {} ({size} bytes)", self.path.display());
        }
    }
}

fn fixture_cert_der() -> Vec<u8> {
    let path =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/nsp9-server-leaf/cert.pem");
    let pem = std::fs::read(path).unwrap();
    let certs: Vec<_> =
        rustls_pemfile::certs(&mut pem.as_slice()).collect::<Result<_, _>>().unwrap();
    certs[0].as_ref().to_vec()
}

fn identity() -> LeaseIdentity {
    LeaseIdentity {
        deployment_id: DEPLOYMENT.to_string(),
        org_id: "tenant-awp2".to_string(),
        team_id: "team-awp2".to_string(),
        region: Some("us-east-1".to_string()),
        tenant_trust: ah_cli::agent::session_isolation::TenantTrust::MutuallyUntrusted,
    }
}

fn action_of(req: &CapturedRequest) -> Option<String> {
    url::form_urlencoded::parse(&req.body)
        .find(|(k, _)| k == "Action")
        .map(|(_, v)| v.into_owned())
}

/// The recording EC2: `RunInstances` answers one pending instance;
/// `DescribeImages` the launch's image with its root device (a contract
/// launch maps its root volume with `DeleteOnTermination`),
/// `CreateSecurityGroup` the run's group (AWP2's launch parameters),
/// `DescribeInstanceTypes` (the launch's instance and vCPU limit check)
/// gives every type two vCPUs, and `DescribeInstances` an empty account.
fn start_ec2() -> MockServer {
    let server = MockServer::start();
    server.route(
        Method::Post,
        "/",
        |req: &CapturedRequest| match action_of(req).as_deref() {
            Some("DescribeImages") => CannedResponse::ok_xml(
                "<DescribeImagesResponse><imagesSet><item><imageId>ami-0awp2clamp</imageId>\
                 <rootDeviceName>/dev/xvda</rootDeviceName></item></imagesSet>\
                 </DescribeImagesResponse>",
            ),
            Some("CreateSecurityGroup") => CannedResponse::ok_xml(
                "<CreateSecurityGroupResponse><return>true</return><groupId>sg-0awp2clamp</groupId>\
                 </CreateSecurityGroupResponse>",
            ),
            Some("RunInstances") => CannedResponse::ok_xml(
                "<RunInstancesResponse><instancesSet><item><instanceId>i-0awp2clamp</instanceId>\
                 <instanceState><code>0</code><name>pending</name></instanceState>\
                 </item></instancesSet></RunInstancesResponse>",
            ),
            Some("DescribeInstanceTypes") => {
                let items: String = url::form_urlencoded::parse(&req.body)
                    .filter(|(k, _)| k.starts_with("InstanceType."))
                    .map(|(_, v)| {
                        format!(
                            "<item><instanceType>{v}</instanceType>\
                             <vCpuInfo><defaultVCpus>2</defaultVCpus></vCpuInfo></item>"
                        )
                    })
                    .collect();
                CannedResponse::ok_xml(format!(
                    "<DescribeInstanceTypesResponse><instanceTypeSet>{items}</instanceTypeSet>\
                     </DescribeInstanceTypesResponse>"
                ))
            }
            _ => CannedResponse::ok_xml(
                "<DescribeInstancesResponse><reservationSet/></DescribeInstancesResponse>",
            ),
        },
    );
    server
}

/// The recording STS: every `AssumeRoleWithWebIdentity` gets a session.
fn start_sts() -> MockServer {
    let server = MockServer::start();
    server.route(Method::Post, "/", |req: &CapturedRequest| {
        let n = req.body.len();
        CannedResponse::ok_xml(format!(
            "<AssumeRoleWithWebIdentityResponse><AssumeRoleWithWebIdentityResult>\
             <Credentials><AccessKeyId>ASIAAWP2CLAMP{n:07}</AccessKeyId>\
             <SecretAccessKey>awp2-clamp-secret</SecretAccessKey>\
             <SessionToken>awp2-clamp-token</SessionToken>\
             <Expiration>{}</Expiration></Credentials>\
             </AssumeRoleWithWebIdentityResult></AssumeRoleWithWebIdentityResponse>",
            (chrono::Utc::now() + chrono::Duration::hours(1))
                .to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
        ))
    });
    server
}

/// The AWS adapter the daemon would build: one that mints contract sessions
/// (`minted`), or one on fixed credentials (the legacy chain). Built off the
/// async runtime (its HTTP client is a blocking one) and wrapped as the
/// daemon wraps it.
async fn aws_adapter(
    ec2: &MockServer,
    sts: &MockServer,
    token_file: PathBuf,
    minted: bool,
) -> Arc<dyn CloudOrchestrator> {
    let ec2_url = ec2.base_url.clone();
    let sts_url = sts.base_url.clone();
    tokio::task::spawn_blocking(move || {
        let config = AwsEc2Config {
            endpoint_override: Some(ec2_url),
            // The run ledgers beside the token, in the test's own directory.
            ledger_dir: token_file.parent().map(|dir| dir.join("ledger")),
            ..AwsEc2Config::default()
        };
        let adapter = if minted {
            AwsEc2Orchestrator::from_session_credentials(
                AwsEnvironment {
                    endpoint_sts: Some(sts_url),
                    region: Some("us-east-1".to_string()),
                    ..AwsEnvironment::default()
                },
                AwsEc2Config {
                    credential: AwsCredentialConfig {
                        selection: CredentialSelection::Session(AwsCredentialSource::WebIdentity),
                        role_arn: Some("arn:aws:iam::123456789012:role/ah-provisioner".to_string()),
                        web_identity: WebIdentityConfig {
                            token_file: Some(token_file),
                            role_arn: None,
                        },
                        ..AwsCredentialConfig::default()
                    },
                    ..config
                },
                None,
            )
            .unwrap()
        } else {
            AwsEc2Orchestrator::new(
                AwsCredentials {
                    access_key_id: "AKIAAWP2LEGACY000001".to_string(),
                    secret_access_key: "awp2-legacy-secret".to_string(),
                    session_token: None,
                    region: "us-east-1".to_string(),
                    expiration: None,
                },
                config,
            )
            .unwrap()
        };
        async_safe_cloud_orchestrator(adapter)
    })
    .await
    .unwrap()
}

/// A REST server whose `vm-sessions/launch` goes through the daemon's cloud
/// launcher over `aws`, with the default maximum session lifetime.
async fn start_server(
    pool: AnyPool,
    aws: Arc<dyn CloudOrchestrator>,
) -> (
    String,
    Arc<BootstrapTokenIssuer>,
    tokio::task::JoinHandle<()>,
) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    drop(listener);
    let config = ServerConfig {
        bind_addr: addr,
        ..Default::default()
    };
    let deps = MockServerDependencies::new(config.clone()).await.unwrap();
    let mut state = deps.into_state();
    let issuer = Arc::new(BootstrapTokenIssuer::with_secret_and_ttl_secs(
        ISSUER_SECRET.to_vec(),
        DEFAULT_BOOTSTRAP_TOKEN_TTL_SECS,
    ));
    let generic = || Arc::new(ah_rest_server::enrollment::iid::GenericIidVerifier::new());
    state.enrollment_service = Some(EnrollmentService {
        token_issuer: issuer.clone(),
        svid_issuer: Arc::new(SvidIssuer::new_self_signed_ca("AWP2 Test CA")),
        aws_iid_verifier: Arc::new(ah_rest_server::enrollment::iid::AwsIidVerifier::new()),
        gcp_iid_verifier: generic(),
        azure_iid_verifier: generic(),
        oci_iid_verifier: generic(),
        k8s_token_verifier: generic(),
        nomad_workload_verifier: generic(),
        db: Arc::clone(&state.db),
        trust_domain: "ah.local".to_string(),
        svid_lifetime_secs: None,
    });
    let leaf = ServerLeafCertificate::default();
    leaf.set(Some(fixture_cert_der()));
    let resolver: CloudOrchestratorResolver = Arc::new(move |_id| Ok(aws.clone()));
    state.vm_session_launcher = DaemonCloudVmSessionLauncher::with_settings(
        pool,
        identity(),
        CloudCallbackSettings {
            public_address: Some("ah-public.example.net".to_string()),
            server_leaf: leaf,
        },
        resolver,
    );
    let server = Server::with_state(config, state).await.unwrap();
    let handle = tokio::spawn(async move {
        server.run().await.unwrap();
    });
    let base = format!("http://{addr}");
    let client = reqwest::Client::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while client.get(format!("{base}/api/v1/healthz")).send().await.is_err() {
        assert!(
            tokio::time::Instant::now() < deadline,
            "the server became healthy"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    (base, issuer, handle)
}

/// What one launch reported, and where.
struct Reported {
    /// The launch response's `session_deadline_unix`.
    response: Option<i64>,
    /// The guest's token's `session_deadline`.
    token: Option<i64>,
    /// The instance lease's `expires_at`, as unix seconds.
    lease: Option<i64>,
    /// The `ah:deadline` tag of every resource of the `RunInstances`.
    tags: Vec<String>,
    /// When the launch was requested and answered.
    before: i64,
}

/// `POST /vm-sessions/launch` for `aws-ec2`, with the operations worker
/// draining the create while the handler waits for an enrollment that never
/// comes (no VM boots here).
async fn launch(log: &TestLog, minted: bool, name: &str) -> Reported {
    let temp = tempfile::TempDir::new().unwrap();
    let token_file = temp.path().join("oidc-token");
    std::fs::write(&token_file, "awp2-oidc-token").unwrap();
    let (ec2, sts) = (start_ec2(), start_sts());
    let aws = aws_adapter(&ec2, &sts, token_file, minted).await;
    let db = Database::open_in_memory().await.unwrap();
    let pool = db.pool().clone();
    let (base, issuer, server) = start_server(pool.clone(), aws.clone()).await;

    let before = chrono::Utc::now().timestamp();
    let body = serde_json::json!({
        "vm_orchestrator": "aws-ec2",
        "vm_name": format!("vm-{name}"),
        "agent": "claude",
        "base_image": "ami-0awp2clamp",
        "server_url": "http://127.0.0.1:43123",
        "server_ca_pin_sha256": "",
        "enrollment_timeout_ms": 8_000,
    });
    let request = tokio::spawn(async move {
        reqwest::Client::new()
            .post(format!("{base}/api/v1/vm-sessions/launch"))
            .json(&body)
            .send()
            .await
            .unwrap()
            .json::<serde_json::Value>()
            .await
            .unwrap()
    });
    // The worker creates while the handler waits for enrollment.
    let mut orchestrators: BTreeMap<String, Arc<dyn CloudOrchestrator>> = BTreeMap::new();
    orchestrators.insert("aws-ec2".to_string(), aws);
    let until = tokio::time::Instant::now() + Duration::from_secs(7);
    let run_instances = loop {
        ah_cli::agent::operations_worker::drain_once(
            &pool,
            &orchestrators,
            "node-awp2",
            DEPLOYMENT,
        )
        .await;
        let runs: Vec<CapturedRequest> = ec2
            .captured()
            .into_iter()
            .filter(|r| action_of(r).as_deref() == Some("RunInstances"))
            .collect();
        if !runs.is_empty() || tokio::time::Instant::now() > until {
            break runs;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    let response = request.await.unwrap();
    server.abort();
    log.line(format!("{name}: response {response}"));
    // Vacuity guard: the create reached EC2.
    assert_eq!(
        run_instances.len(),
        1,
        "{name}: one RunInstances was recorded"
    );
    let form: BTreeMap<String, String> =
        url::form_urlencoded::parse(&run_instances[0].body).into_owned().collect();
    log.line(format!("{name}: RunInstances {form:?}"));
    let tags: Vec<String> = form
        .iter()
        .filter(|(k, v)| k.ends_with(".Key") && v.as_str() == "ah:deadline")
        .map(|(k, _)| form[&format!("{}.Value", k.trim_end_matches(".Key"))].clone())
        .collect();
    // The token the guest receives, from the instance's `UserData`.
    let user_data = form.get("UserData").expect("RunInstances carries UserData");
    let decoded = String::from_utf8(ah_cloud_bootstrap::base64_decode(user_data).unwrap()).unwrap();
    let yaml = decoded.strip_prefix("#cloud-config\n").expect("a cloud-config document");
    let doc: serde_yaml::Value = serde_yaml::from_str(yaml).unwrap();
    let content = doc["write_files"][0]["content"].as_str().expect("bootstrap.json");
    let payload: BootstrapPayload = serde_json::from_str(content).unwrap();
    let token = payload.enrollment.token.expect("the payload carries the token");
    let claims = issuer.validate(&token).expect("the server's issuer signed the token");
    let jti = response["bootstrap_jti"].as_str().expect("bootstrap_jti");
    let lease = LeaseStore::new(&pool)
        .get(&format!("lease-{jti}"))
        .await
        .unwrap()
        .expect("the instance lease exists");
    log.line(format!("{name}: lease expires_at {:?}", lease.expires_at));
    Reported {
        response: response["session_deadline_unix"].as_i64(),
        token: claims.session_deadline,
        lease: lease
            .expires_at
            .as_deref()
            .map(|at| chrono::DateTime::parse_from_rfc3339(at).expect("RFC 3339").timestamp()),
        tags,
        before,
    }
}

fn tag_form(unix: i64) -> String {
    chrono::DateTime::<chrono::Utc>::from_timestamp(unix, 0)
        .unwrap()
        .format("%Y-%m-%dT%H:%M:%SZ")
        .to_string()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rest_launch_reports_the_clamped_deadline_everywhere() {
    let log = TestLog::new("rest_launch_reports_the_clamped_deadline_everywhere");
    let cap = 4 * 60 * 60;
    let lifetime = i64::try_from(ah_local_db::DEFAULT_MAX_SESSION_LIFETIME_SECS).unwrap();

    // A conformant AWS adapter: the 24-hour lifetime is clamped to 4 hours,
    // and every report says so.
    let clamped = launch(&log, true, "awp2-minted").await;
    let deadline = clamped.response.expect("the response reports the deadline");
    assert!(
        (clamped.before + cap..=clamped.before + cap + 60).contains(&deadline),
        "the deadline is the launch plus 4 h, not plus 24 h: {deadline} (launch {})",
        clamped.before
    );
    assert_eq!(clamped.token, Some(deadline), "the token carries it");
    assert_eq!(clamped.lease, Some(deadline), "the lease records it");
    assert_eq!(
        clamped.tags.len(),
        3,
        "instance, volume and interface are tagged"
    );
    assert!(
        clamped.tags.iter().all(|t| *t == tag_form(deadline)),
        "the instance's tag is the same deadline: {:?}",
        clamped.tags
    );

    // Negative control: the legacy chain's launcher reports no limit, so the
    // session keeps its 24-hour lifetime everywhere it is reported.
    let unclamped = launch(&log, false, "awp2-legacy").await;
    let deadline = unclamped.response.expect("the response reports the deadline");
    assert!(
        (unclamped.before + lifetime..=unclamped.before + lifetime + 60).contains(&deadline),
        "the lifetime is kept: {deadline} (launch {})",
        unclamped.before
    );
    assert_eq!(unclamped.token, Some(deadline));
    assert_eq!(unclamped.lease, Some(deadline));
    assert!(
        unclamped.tags.is_empty(),
        "the legacy chain tags nothing of the contract's"
    );
}
