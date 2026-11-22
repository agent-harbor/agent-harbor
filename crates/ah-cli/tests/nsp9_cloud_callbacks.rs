// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! NSP9: a cloud launch's guest callbacks and server TLS pin.
//!
//! The launch runs through the production path: the daemon's cloud launcher
//! (`DaemonCloudVmSessionLauncher`) reserves the lease and enqueues the
//! create, the operations worker (`drain_once`) runs it through the real
//! `AwsEc2Orchestrator`, and the guest's bootstrap payload is read back out of
//! the `UserData` of the recorded `RunInstances` request.
//!
//! Mocks (`allowed_mocks`, NSP9 plan): the EC2 endpoint is the in-process
//! recording server (`ah_cloud_vm::mock_http`), because EC2 costs money and
//! cannot run in CI; the request is asserted at the wire. The daemon's fleet
//! listener certificate is a checked-in fixture
//! (`tests/fixtures/nsp9-server-leaf/`), whose pin was computed with openssl
//! when the fixture was made, so the expected value does not come from the
//! code under test. The guest-side check is the real in-guest pickup client
//! (`ah_cloud_bootstrap::fetch_bootstrap_payload`) against a local TLS server
//! presenting that certificate, because the guest image is not built here.
//!
//! Vacuity guards: the recorded `RunInstances` request is asserted present and
//! its payload decoded; the guest-side check is shown to accept the derived
//! pin before it is shown to refuse a wrong one. Negative controls: a launch
//! without `cloud.public-address` is refused naming it; an empty pin is
//! refused before any EC2 call; a wrong pin is detected by the guest-side
//! check. Falsifying mutation (performed by hand during NSP9): passing the
//! loopback URLs through for cloud turns
//! `e2e_nsp9_callbacks_derive_from_configured_address` red.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use ah_cli::agent::cloud_callbacks::{CloudCallbackSettings, ServerLeafCertificate};
use ah_cli::agent::cloud_vm_session_launcher::{
    CloudOrchestratorResolver, DaemonCloudVmSessionLauncher, LeaseIdentity,
    async_safe_cloud_orchestrator,
};
use ah_cloud_bootstrap::{BootstrapPayload, SecondStageDescriptor};
use ah_cloud_vm::CloudOrchestrator;
use ah_cloud_vm::aws::{AwsCredentials, AwsEc2Config, AwsEc2Orchestrator};
use ah_cloud_vm::mock_http::{CannedResponse, CapturedRequest, Method, MockServer};
use ah_local_db::{AnyPool, Database};
use ah_rest_server::vm_session_launcher::{VmLaunchSpec, VmSessionLauncher};

/// A per-test log file (the repository's test guideline): the full trace
/// goes there, and its path and size are printed only when the test fails.
struct TestLog {
    path: PathBuf,
    file: Mutex<std::fs::File>,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("nsp9-test-logs");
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
    assert_eq!(certs.len(), 1, "the fixture holds one certificate");
    certs[0].as_ref().to_vec()
}

fn fixture_pin() -> String {
    std::fs::read_to_string(fixture("leaf-sha256.txt")).unwrap().trim().to_string()
}

fn identity() -> LeaseIdentity {
    LeaseIdentity {
        deployment_id: "deploy-nsp9".to_string(),
        org_id: "tenant-nsp9".to_string(),
        team_id: "team-nsp9".to_string(),
        region: Some("eu-west-3".to_string()),
        tenant_trust: ah_cli::agent::session_isolation::TenantTrust::MutuallyUntrusted,
    }
}

/// A launch as the CLI hands it to the daemon: the daemon's own loopback
/// URLs and no pin.
fn spec(jti: &str) -> VmLaunchSpec {
    VmLaunchSpec {
        vm_orchestrator: "aws-ec2".to_string(),
        vm_name: format!("vm-{jti}"),
        allow_kvm: None,
        base_image: None,
        starting_point_selection: None,
        cpus: None,
        memory_mb: None,
        disk_gb: None,
        bootstrap_jwt: "jwt-nsp9".to_string(),
        bootstrap_jti: jti.to_string(),
        server_url: "http://127.0.0.1:43123".to_string(),
        fleet_url: Some("https://127.0.0.1:4433".to_string()),
        server_ca_pin_sha256: String::new(),
        org_id: "tenant-nsp9".to_string(),
        project_id: Some("proj-nsp9".to_string()),
        runtime_env: BTreeMap::new(),
        session_id: None,
        session_deadline_unix: None,
        fs_snapshots: None,
    }
}

/// The EC2 Query-API `Action` of a recorded request, from its parsed form
/// body.
fn action_of(req: &CapturedRequest) -> Option<String> {
    url::form_urlencoded::parse(&req.body)
        .find(|(k, _)| k == "Action")
        .map(|(_, v)| v.into_owned())
}

/// The recording EC2 endpoint, dispatching on the parsed `Action`.
fn start_ec2() -> MockServer {
    let server = MockServer::start();
    server.route(
        Method::Post,
        "/",
        |req: &CapturedRequest| match action_of(req).as_deref() {
            // The AH base image, tagged as the launcher selects it (NSP10,
            // `specs/Cloud-VM-Adapters.md` § "Base image lookup").
            Some("DescribeImages") => CannedResponse::ok_xml(
                "<DescribeImagesResponse><imagesSet><item><imageId>ami-0nsp9</imageId>\
             <architecture>x86_64</architecture>\
             <rootDeviceName>/dev/xvda</rootDeviceName><tagSet>\
             <item><key>ah-name</key><value>agent-harbor-base-x86_64</value></item>\
             <item><key>ah-arch</key><value>x86_64</value></item>\
             <item><key>ah-channel</key><value>stable</value></item>\
             <item><key>ah-version</key><value>2026.11.01</value></item>\
             </tagSet></item></imagesSet></DescribeImagesResponse>",
            ),
            Some("RunInstances") => CannedResponse::ok_xml(
                "<RunInstancesResponse><instancesSet><item><instanceId>i-0nsp9cb</instanceId>\
             </item></instancesSet></RunInstancesResponse>",
            ),
            _ => CannedResponse::ok_xml("<Response/>"),
        },
    );
    server
}

/// The real AWS adapter against `server`, built off the async runtime (its
/// HTTP client is a blocking one) and wrapped as the daemon wraps it.
async fn aws_against(server: &MockServer) -> Arc<dyn CloudOrchestrator> {
    let endpoint = server.base_url.clone();
    tokio::task::spawn_blocking(move || {
        async_safe_cloud_orchestrator(
            AwsEc2Orchestrator::new(
                AwsCredentials {
                    access_key_id: "AKIANSP9CALLBACKS".to_string(),
                    secret_access_key: "unused".to_string(),
                    session_token: None,
                    region: "eu-west-3".to_string(),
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

/// Launch `spec` through the daemon's cloud launcher and run the operations
/// worker once. Returns the launch's result.
async fn launch(
    pool: &AnyPool,
    aws: Arc<dyn CloudOrchestrator>,
    settings: CloudCallbackSettings,
    spec: &VmLaunchSpec,
) -> Result<(), String> {
    let resolver_aws = aws.clone();
    let resolver: CloudOrchestratorResolver = Arc::new(move |_id| Ok(resolver_aws.clone()));
    let daemon =
        DaemonCloudVmSessionLauncher::with_settings(pool.clone(), identity(), settings, resolver);
    // The REST handler reserves the lease before it mints the token, then
    // launches with the minted token.
    let mut unminted = spec.clone();
    unminted.bootstrap_jwt = String::new();
    daemon.reserve_instance_lease(&unminted).await?;
    let launched = daemon.launch(spec).await;
    let mut orchestrators: BTreeMap<String, Arc<dyn CloudOrchestrator>> = BTreeMap::new();
    orchestrators.insert("aws-ec2".to_string(), aws);
    ah_cli::agent::operations_worker::drain_once(pool, &orchestrators, "node-nsp9", "deploy-nsp9")
        .await;
    launched
}

/// The bootstrap payload carried in a `RunInstances` request's `UserData`.
fn payload_of(run_instances: &CapturedRequest) -> (BootstrapPayload, String) {
    let form: BTreeMap<String, String> =
        url::form_urlencoded::parse(&run_instances.body).into_owned().collect();
    let user_data = form.get("UserData").expect("RunInstances carries UserData");
    let decoded = String::from_utf8(ah_cloud_bootstrap::base64_decode(user_data).unwrap()).unwrap();
    let yaml = decoded.strip_prefix("#cloud-config\n").expect("a cloud-config document");
    let doc: serde_yaml::Value = serde_yaml::from_str(yaml).unwrap();
    let content = doc["write_files"][0]["content"].as_str().expect("bootstrap.json content");
    (serde_json::from_str(content).unwrap(), decoded)
}

fn run_instances(server: &MockServer) -> Vec<CapturedRequest> {
    server
        .captured()
        .into_iter()
        .filter(|r| action_of(r).as_deref() == Some("RunInstances"))
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_nsp9_callbacks_derive_from_configured_address() {
    let log = TestLog::new("e2e_nsp9_callbacks_derive_from_configured_address");
    let leaf = ServerLeafCertificate::default();
    leaf.set(Some(fixture_cert_der()));

    // ---- With a configured public address. ----
    let db = Database::open_in_memory().await.unwrap();
    let server = start_ec2();
    let aws = aws_against(&server).await;
    let settings = CloudCallbackSettings {
        public_address: Some("ah-public.example.net".to_string()),
        server_leaf: leaf.clone(),
    };
    launch(db.pool(), aws, settings, &spec("nsp9-cb-configured"))
        .await
        .expect("a launch with a public address goes through");
    let runs = run_instances(&server);
    // Vacuity guard: the create reached EC2 and its payload decodes.
    assert_eq!(runs.len(), 1, "one RunInstances request was recorded");
    let (payload, user_data) = payload_of(&runs[0]);
    log.line(format!("enrollment: {:?}", payload.enrollment));
    assert_eq!(
        payload.enrollment.server_url,
        "http://ah-public.example.net:43123"
    );
    assert_eq!(
        payload.enrollment.fleet_url.as_deref(),
        Some("https://ah-public.example.net:4433")
    );
    assert_eq!(
        payload.enrollment.server_tls_pin_sha256,
        fixture_pin(),
        "the pin is the fleet listener certificate's"
    );
    assert!(
        !user_data.contains("127.0.0.1"),
        "no loopback address reaches a cloud guest"
    );

    // ---- Without one: refused, the setting named, nothing created. ----
    let db = Database::open_in_memory().await.unwrap();
    let server = start_ec2();
    let aws = aws_against(&server).await;
    let settings = CloudCallbackSettings {
        public_address: None,
        server_leaf: leaf.clone(),
    };
    let refused = launch(db.pool(), aws, settings, &spec("nsp9-cb-unset")).await;
    log.line(format!("refusal: {refused:?}"));
    let reason = refused.expect_err("a cloud launch without a public address is refused");
    assert!(
        reason.contains("cloud.public-address"),
        "the setting is named: {reason}"
    );
    assert!(server.captured().is_empty(), "nothing reached EC2");
}

/// A TLS server presenting the fixture certificate on a pickup endpoint.
/// Returns its port and the requests it saw (header blocks).
async fn start_tls_pickup(payload: Vec<u8>) -> (u16, Arc<Mutex<Vec<String>>>) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio_rustls::rustls;

    let provider = rustls::crypto::aws_lc_rs::default_provider();
    let _ = provider.clone().install_default();
    let certs = rustls_pemfile::certs(&mut std::fs::read(fixture("cert.pem")).unwrap().as_slice())
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    let key =
        rustls_pemfile::private_key(&mut std::fs::read(fixture("key.pem")).unwrap().as_slice())
            .unwrap()
            .unwrap();
    let mut config = rustls::ServerConfig::builder_with_provider(Arc::new(provider))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(certs, key)
        .unwrap();
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(config));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let seen: Arc<Mutex<Vec<String>>> = Arc::default();
    let seen_by_server = seen.clone();
    tokio::spawn(async move {
        loop {
            let Ok((tcp, _)) = listener.accept().await else {
                continue;
            };
            let acceptor = acceptor.clone();
            let seen = seen_by_server.clone();
            let payload = payload.clone();
            tokio::spawn(async move {
                // A refused handshake (the pin mismatch) ends here, before
                // any request byte is read.
                let Ok(mut tls) = acceptor.accept(tcp).await else {
                    return;
                };
                let mut buf = Vec::new();
                let mut chunk = [0u8; 4096];
                while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
                    match tls.read(&mut chunk).await {
                        Ok(0) | Err(_) => return,
                        Ok(n) => buf.extend_from_slice(&chunk[..n]),
                    }
                }
                seen.lock().unwrap().push(String::from_utf8_lossy(&buf).to_string());
                let head = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    payload.len()
                );
                let _ = tls.write_all(head.as_bytes()).await;
                let _ = tls.write_all(&payload).await;
                let _ = tls.shutdown().await;
            });
        }
    });
    (port, seen)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_empty_tls_pin_is_refused_and_derived_pin_is_correct() {
    let log = TestLog::new("test_empty_tls_pin_is_refused_and_derived_pin_is_correct");

    // ---- The derived pin is the SHA-256 of the leaf certificate (DER). ----
    let der = fixture_cert_der();
    let leaf = ServerLeafCertificate::default();
    assert_eq!(leaf.pin(), None, "no certificate, no pin");
    leaf.set(Some(der.clone()));
    let derived = leaf.pin().expect("a pin once the certificate is known");
    log.line(format!(
        "derived pin {derived}, openssl pin {}",
        fixture_pin()
    ));
    assert_eq!(
        derived,
        fixture_pin(),
        "matches the pin openssl computed for the fixture"
    );
    assert_eq!(derived, ah_cloud_bootstrap::tls_leaf_pin_sha256(&der));

    // ---- An empty pin is refused before RunInstances. ----
    let db = Database::open_in_memory().await.unwrap();
    let server = start_ec2();
    let aws = aws_against(&server).await;
    let settings = CloudCallbackSettings {
        public_address: Some("ah-public.example.net".to_string()),
        // The daemon knows no certificate and the launch brings no pin.
        server_leaf: ServerLeafCertificate::default(),
    };
    let refused = launch(db.pool(), aws, settings, &spec("nsp9-pin-empty")).await;
    log.line(format!("refusal: {refused:?}"));
    let reason = refused.expect_err("a launch with no pin is refused");
    assert!(
        reason.contains("TLS pin"),
        "the reason names the pin: {reason}"
    );
    assert!(
        server.captured().is_empty(),
        "no EC2 call was made, RunInstances least of all"
    );

    // ---- The guest-side check: the derived pin passes, a wrong one fails. ----
    let staged = ah_cloud_bootstrap::BootstrapPayload::new(
        "vm-nsp9-guest",
        "tenant-nsp9",
        "proj-nsp9",
        ah_cloud_bootstrap::CreatorCredential {
            ssh_authorized_key: String::new(),
            ssh_from_cidrs: vec![],
            ssh_user: "agent".to_string(),
            purpose: "nsp9".to_string(),
        },
        ah_cloud_bootstrap::EnrollmentDetails {
            server_url: "https://ah-public.example.net:43123".to_string(),
            fleet_url: None,
            server_spiffe_id: "spiffe://ah.local/ah/serve/nsp9".to_string(),
            server_tls_pin_sha256: derived.clone(),
            method: ah_cloud_bootstrap::EnrollmentMethod::JwtToken,
            token: Some("jwt".to_string()),
            token_jti: Some("jti".to_string()),
            token_expires_at: None,
            iid_attestor: None,
            feature_set_hint: vec![],
        },
    );
    let (port, seen) = start_tls_pickup(serde_json::to_vec(&staged).unwrap()).await;
    let descriptor = |pin: &str| {
        SecondStageDescriptor::new(
            format!("https://127.0.0.1:{port}/api/v1/executors/bootstrap-pickup/vm-nsp9-guest"),
            "pickup-bearer-nsp9",
            (chrono::Utc::now() + chrono::Duration::minutes(5)).to_rfc3339(),
            pin.to_string(),
        )
    };
    let fetched =
        ah_cloud_bootstrap::fetch_bootstrap_payload(&descriptor(&derived), chrono::Utc::now())
            .await
            .expect("the guest accepts the server under the derived pin");
    assert_eq!(fetched.vm_id, "vm-nsp9-guest");
    assert_eq!(
        seen.lock().unwrap().len(),
        1,
        "the request reached the server"
    );
    assert!(seen.lock().unwrap()[0].contains("pickup-bearer-nsp9"));

    // Negative control: one changed digit in the pin.
    let mut wrong = derived.clone().into_bytes();
    wrong[0] = if wrong[0] == b'0' { b'1' } else { b'0' };
    let wrong = String::from_utf8(wrong).unwrap();
    let err = ah_cloud_bootstrap::fetch_bootstrap_payload(&descriptor(&wrong), chrono::Utc::now())
        .await
        .expect_err("the guest refuses a server that does not match its pin");
    log.line(format!("wrong-pin error: {err}"));
    assert!(err.to_string().contains("tls pin mismatch"), "{err}");
    assert_eq!(
        seen.lock().unwrap().len(),
        1,
        "nothing, the bearer token least of all, reached the server under the wrong pin"
    );
}
