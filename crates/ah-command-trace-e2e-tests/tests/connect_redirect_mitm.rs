// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use std::{collections::HashMap, net::SocketAddr, path::PathBuf, process::Output, sync::Arc};

use llm_api_proxy::{
    mitm::{
        GeneratedCa, GeneratedServerCertificate, MitmRoute, TlsMitmConfig, TlsMitmProxy,
        generate_ca, issue_server_certificate, write_ca_to_dir,
    },
    notification_socket::ExpectedEventRequest,
};
use tempfile::tempdir;
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
    process::Command,
    sync::{broadcast, mpsc},
    time::{Duration, timeout},
};
use tokio_rustls::{
    TlsAcceptor,
    rustls::{
        ServerConfig,
        crypto::aws_lc_rs,
        pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer},
    },
};

const CHILD_TIMEOUT: Duration = Duration::from_secs(15);
const OBSERVE_TIMEOUT: Duration = Duration::from_secs(5);
const ORIGIN_ACCEPT_TIMEOUT: Duration = Duration::from_millis(800);

#[derive(Debug)]
struct UpstreamObservedRequest {
    request_head: String,
    body: Vec<u8>,
}

#[cfg_attr(not(any(target_os = "macos", target_os = "linux")), ignore)]
#[tokio::test]
async fn shim_redirects_https_child_to_raw_tls_mitm_and_local_upstream() {
    let temp = tempdir().expect("tempdir");
    let origin_host = "api.test.local";

    let mitm_ca = generate_ca("agent-harbor-shim-mitm-e2e-ca").expect("generate mitm ca");
    let (mitm_ca_cert_path, mitm_ca_key_path) =
        write_ca_to_dir(&mitm_ca, temp.path()).expect("write mitm ca");

    let upstream_ca =
        generate_ca("agent-harbor-shim-upstream-e2e-ca").expect("generate upstream ca");
    let upstream_leaf = issue_server_certificate(
        &upstream_ca.cert_pem,
        &upstream_ca.key_pem,
        &["localhost".to_string()],
    )
    .expect("issue upstream leaf");
    let upstream_ca_path = temp.path().join("upstream-ca.pem");
    std::fs::write(&upstream_ca_path, upstream_ca.cert_pem.as_bytes()).expect("write upstream ca");

    let origin_listener = TcpListener::bind("127.0.0.1:0").await.expect("bind origin sentinel");
    let origin_addr = origin_listener.local_addr().expect("origin local addr");
    let origin_task = tokio::spawn(capture_origin_connect(origin_listener));

    let (upstream_addr, mut upstream_rx) = start_upstream_https(upstream_ca, upstream_leaf).await;

    let (capture_tx, mut capture_rx) = broadcast::channel(8);
    let (event_tx, mut event_rx) = broadcast::channel(8);
    let mitm = TlsMitmProxy::bind(TlsMitmConfig {
        spend_gate: None,
        listen_addr: "127.0.0.1:0".parse().expect("listen addr"),
        ca_cert_path: mitm_ca_cert_path.clone(),
        ca_key_path: mitm_ca_key_path,
        routes: HashMap::from([(
            origin_host.to_string(),
            MitmRoute {
                upstream_base_url: format!("https://localhost:{}", upstream_addr.port()),
                custom_backend_base_url: None,
            },
        )]),
        upstream_ca_cert_path: Some(upstream_ca_path),
        enable_http2: true,
        capture_tx: Some(capture_tx),
        event_tx: Some(event_tx),
        request_shield_runtime: None,
        response_rehydrator: None,
        telemetry: None,
        shield_event_tx: None,
        pattern_event_tx: None,
        allowlist: None,
        plaintext_artifacts: None,
        credential_broker: None,
        request_record_tee: None,
        capture_attribution: Default::default(),
        account_cache: Default::default(),
        monitor_bootstrap: None,
        notification_injector: None,
        task_tracker: None,
        collection_mode: None,
    })
    .await
    .expect("bind mitm");
    let mitm_addr = mitm.local_addr().expect("mitm addr");
    let mitm_task = tokio::spawn(mitm.run());

    let redirect_rule = format!("{origin_addr}={mitm_addr}");
    let child_output = run_https_child(
        origin_addr,
        origin_host,
        &mitm_ca_cert_path,
        "/v1/messages?trace=shim-mitm",
        &redirect_rule,
    )
    .await;
    assert!(
        child_output.status.success(),
        "https_origin_client failed: stdout={} stderr={}",
        String::from_utf8_lossy(&child_output.stdout),
        String::from_utf8_lossy(&child_output.stderr)
    );
    let child_stdout = String::from_utf8_lossy(&child_output.stdout);
    assert!(child_stdout.contains("HTTP/1.1 201 Created"));
    assert!(child_stdout.contains(r#"{"ok":true,"source":"shim-upstream"}"#));

    let observed = timeout(OBSERVE_TIMEOUT, upstream_rx.recv())
        .await
        .expect("upstream receive timed out")
        .expect("upstream observed request");
    assert!(observed.request_head.starts_with("POST /v1/messages?trace=shim-mitm HTTP/1.1"));
    assert!(observed.request_head.contains("x-child-helper: https_origin_client"));
    assert!(String::from_utf8_lossy(&observed.body).contains("shim-mitm-test-model"));

    let capture = timeout(OBSERVE_TIMEOUT, capture_rx.recv())
        .await
        .expect("MITM capture timed out")
        .expect("MITM capture metadata");
    assert_eq!(capture.origin_host, origin_host);
    assert_eq!(capture.method, "POST");
    assert_eq!(capture.path, "/v1/messages?trace=shim-mitm");
    assert_eq!(capture.status, 201);
    assert!(capture.upstream_url.starts_with("https://localhost:"));

    let event = timeout(OBSERVE_TIMEOUT, event_rx.recv())
        .await
        .expect("MITM event timed out")
        .expect("MITM expected event");
    match event {
        ExpectedEventRequest::LlmApiCall(data) => {
            // EP14: the provider host has its own field; the session field carries
            // the AH session, which this capture was not given.
            assert_eq!(data.provider_host.as_slice(), origin_host.as_bytes());
            assert!(data.session_id.is_empty());
            assert_eq!(data.model_str().expect("model"), "shim-mitm-test-model");
            assert_eq!(data.message_count, 1);
            assert!(
                data.response_summary_str()
                    .expect("summary")
                    .contains("\"source\":\"shim-upstream\"")
            );
        }
        other => panic!("expected LlmApiCall event, got {other:?}"),
    }

    let origin_seen = origin_task.await.expect("origin sentinel task");
    assert_eq!(origin_seen, None, "origin listener saw a direct connection");

    mitm_task.abort();
}

#[cfg_attr(not(any(target_os = "macos", target_os = "linux")), ignore)]
#[tokio::test]
async fn raw_tls_mitm_launcher_runs_child_under_shim_redirect_and_writes_artifacts() {
    let temp = tempdir().expect("tempdir");
    let out_dir = temp.path().join("launcher-output");
    let origin_host = "api.launcher.test.local";

    let upstream_ca =
        generate_ca("agent-harbor-launcher-upstream-e2e-ca").expect("generate upstream ca");
    let upstream_leaf = issue_server_certificate(
        &upstream_ca.cert_pem,
        &upstream_ca.key_pem,
        &["localhost".to_string()],
    )
    .expect("issue upstream leaf");
    let upstream_ca_path = temp.path().join("upstream-ca.pem");
    std::fs::write(&upstream_ca_path, upstream_ca.cert_pem.as_bytes()).expect("write upstream ca");

    let origin_listener = TcpListener::bind("127.0.0.1:0").await.expect("bind origin sentinel");
    let origin_addr = origin_listener.local_addr().expect("origin local addr");
    let origin_task = tokio::spawn(capture_origin_connect(origin_listener));

    let (upstream_addr, mut upstream_rx) = start_upstream_https(upstream_ca, upstream_leaf).await;

    let launcher_output = run_launcher_child(
        origin_addr,
        origin_host,
        &upstream_ca_path,
        upstream_addr,
        &out_dir,
        "/v1/messages?trace=launcher",
    )
    .await;
    assert!(
        launcher_output.status.success(),
        "raw-tls-mitm-launch failed: stdout={} stderr={}",
        String::from_utf8_lossy(&launcher_output.stdout),
        String::from_utf8_lossy(&launcher_output.stderr)
    );
    let launcher_stdout = String::from_utf8_lossy(&launcher_output.stdout);
    assert!(launcher_stdout.contains("raw TLS MITM plaintext artifacts"));
    assert!(launcher_stdout.contains(&out_dir.join("plaintext").display().to_string()));

    let child_stdout =
        std::fs::read_to_string(out_dir.join("child.stdout.log")).expect("read child stdout");
    assert!(child_stdout.contains("HTTP/1.1 201 Created"));
    assert!(child_stdout.contains(r#"{"ok":true,"source":"shim-upstream"}"#));

    let observed = timeout(OBSERVE_TIMEOUT, upstream_rx.recv())
        .await
        .expect("upstream receive timed out")
        .expect("upstream observed request");
    assert!(observed.request_head.starts_with("POST /v1/messages?trace=launcher HTTP/1.1"));
    assert!(observed.request_head.contains("x-child-helper: https_origin_client"));

    let captures =
        std::fs::read_to_string(out_dir.join("captures.ndjson")).expect("read capture log");
    assert!(captures.contains(r#""origin_host":"api.launcher.test.local""#));
    assert!(captures.contains(r#""path":"/v1/messages?trace=launcher""#));
    assert!(captures.contains(r#""status":201"#));

    let plaintext_dir = out_dir.join("plaintext");
    let request_head = std::fs::read_to_string(plaintext_dir.join("0001.request.txt"))
        .expect("read plaintext request head");
    assert!(request_head.starts_with("POST /v1/messages?trace=launcher HTTP/1.1"));
    assert!(request_head.contains("x-child-helper: https_origin_client"));
    let request_body = std::fs::read(plaintext_dir.join("0001.request.body"))
        .expect("read plaintext request body");
    assert!(String::from_utf8_lossy(&request_body).contains("shim-mitm-test-model"));
    let response_head = std::fs::read_to_string(plaintext_dir.join("0001.response.txt"))
        .expect("read plaintext response head");
    assert!(response_head.starts_with("HTTP/1.1 201 Created"));
    assert!(response_head.contains("content-type: application/json"));
    let response_body = std::fs::read(plaintext_dir.join("0001.response.body"))
        .expect("read plaintext response body");
    assert_eq!(
        String::from_utf8_lossy(&response_body),
        r#"{"ok":true,"source":"shim-upstream"}"#
    );

    let launcher_metadata =
        std::fs::read_to_string(out_dir.join("launcher.json")).expect("read launcher metadata");
    assert!(launcher_metadata.contains(&format!(r#""origin": "{}""#, origin_addr)));
    assert!(launcher_metadata.contains(&format!(r#""redirect_rule": "{}="#, origin_addr)));
    assert!(launcher_metadata.contains(r#""plaintext""#));

    let origin_seen = origin_task.await.expect("origin sentinel task");
    assert_eq!(origin_seen, None, "origin listener saw a direct connection");
}

#[tokio::test]
async fn raw_tls_mitm_launcher_runs_node_child_without_native_interpose() {
    run_node_launcher_case(false).await;
}

/// The matrix's capture chains set `AH_CMDTRACE_CONNECT_REDIRECT_FAIL_CLOSED`
/// on the process that starts the capture wrapper (SRS-AREQ1). The Node agent
/// it launches inherits it, so its JS connect shim refuses a host the redirect
/// does not cover while the redirected provider request still goes through.
#[tokio::test]
async fn raw_tls_mitm_launcher_node_child_fails_closed_for_unredirected_hosts() {
    run_node_launcher_case(true).await;
}

/// A reserved name (RFC 2606) no redirect rule names. Refused before any
/// lookup when fail-closed works; at worst a failing DNS query when it does
/// not, never a connection.
const UNREDIRECTED_NODE_HOST: &str = "unredirected.node-launcher.invalid";

async fn run_node_launcher_case(fail_closed: bool) {
    let temp = tempdir().expect("tempdir");
    let out_dir = temp.path().join("node-launcher-output");
    let origin_host = "api.node-launcher.test.local";

    let upstream_ca =
        generate_ca("agent-harbor-node-launcher-upstream-e2e-ca").expect("generate upstream ca");
    let upstream_leaf = issue_server_certificate(
        &upstream_ca.cert_pem,
        &upstream_ca.key_pem,
        &["localhost".to_string()],
    )
    .expect("issue upstream leaf");
    let upstream_ca_path = temp.path().join("upstream-ca.pem");
    std::fs::write(&upstream_ca_path, upstream_ca.cert_pem.as_bytes()).expect("write upstream ca");

    let origin_listener = TcpListener::bind("127.0.0.1:0").await.expect("bind origin sentinel");
    let origin_addr = origin_listener.local_addr().expect("origin local addr");
    let origin_task = tokio::spawn(capture_origin_connect(origin_listener));

    let (upstream_addr, mut upstream_rx) = start_upstream_https(upstream_ca, upstream_leaf).await;

    let child_script = temp.path().join("node_https_child.cjs");
    std::fs::write(
        &child_script,
        r#"
const https = require("node:https");
const net = require("node:net");

const url = process.argv[2];
const unredirectedHost = process.argv[3];

// With an unredirected host given, first require that a connect to it is
// refused (fail-closed), then make the redirected request.
function checkUnredirectedRefused(next) {
  if (!unredirectedHost) return next();
  const socket = net.connect(443, unredirectedHost, () => {
    console.error(`connected to ${unredirectedHost}`);
    process.exit(3);
  });
  socket.on("error", (error) => {
    if (error.code !== "ECONNREFUSED") {
      console.error(`unexpected error for ${unredirectedHost}: ${error.code} ${error.message}`);
      process.exit(4);
    }
    process.stdout.write(`refused ${unredirectedHost}\n`);
    next();
  });
}
const body = JSON.stringify({
  model: "node-shim-test-model",
  messages: [{ role: "user", content: "hello from node" }],
});

const request = https.request(url, {
  method: "POST",
  headers: {
    "content-type": "application/json",
    "content-length": Buffer.byteLength(body),
    "x-child-helper": "node-connect-redirect",
  },
}, (response) => {
  const chunks = [];
  response.on("data", (chunk) => chunks.push(chunk));
  response.on("end", () => {
    process.stdout.write(`HTTP/${response.httpVersion} ${response.statusCode} ${response.statusMessage}\n`);
    process.stdout.write(Buffer.concat(chunks).toString("utf8"));
    process.exit(response.statusCode === 201 ? 0 : 2);
  });
});

request.on("error", (error) => {
  console.error(error.stack || error.message);
  process.exit(1);
});

checkUnredirectedRefused(() => request.end(body));
"#,
    )
    .expect("write node child");

    let request_path = "/v1/messages?trace=node-launcher";
    let launcher_output = run_launcher_node_child(
        origin_addr,
        origin_host,
        &upstream_ca_path,
        upstream_addr,
        &out_dir,
        NodeChild {
            script: &child_script,
            request_path,
            fail_closed,
        },
    )
    .await;
    assert!(
        launcher_output.status.success(),
        "raw-tls-mitm-launch node redirect failed: stdout={} stderr={}",
        String::from_utf8_lossy(&launcher_output.stdout),
        String::from_utf8_lossy(&launcher_output.stderr)
    );

    let child_stdout =
        std::fs::read_to_string(out_dir.join("child.stdout.log")).expect("read child stdout");
    assert!(child_stdout.contains("HTTP/1.1 201 Created"));
    assert!(child_stdout.contains(r#"{"ok":true,"source":"shim-upstream"}"#));
    assert_eq!(
        child_stdout.contains(&format!("refused {UNREDIRECTED_NODE_HOST}")),
        fail_closed,
        "{child_stdout}"
    );

    let observed = timeout(OBSERVE_TIMEOUT, upstream_rx.recv())
        .await
        .expect("upstream receive timed out")
        .expect("upstream observed request");
    assert!(
        observed
            .request_head
            .starts_with("POST /v1/messages?trace=node-launcher HTTP/1.1")
    );
    assert!(observed.request_head.contains("x-child-helper: node-connect-redirect"));
    assert!(String::from_utf8_lossy(&observed.body).contains("node-shim-test-model"));

    let launcher_metadata =
        std::fs::read_to_string(out_dir.join("launcher.json")).expect("read launcher metadata");
    assert!(launcher_metadata.contains(r#""mode": "node""#));
    assert!(launcher_metadata.contains("api.node-launcher.test.local"));
    assert!(!launcher_metadata.contains("DYLD_INSERT_LIBRARIES"));
    assert!(!launcher_metadata.contains("LD_PRELOAD"));

    let origin_seen = origin_task.await.expect("origin sentinel task");
    assert_eq!(origin_seen, None, "origin listener saw a direct connection");
}

async fn run_https_child(
    origin_addr: SocketAddr,
    origin_host: &str,
    ca_cert_path: &std::path::Path,
    request_path: &str,
    redirect_rule: &str,
) -> Output {
    let helper = https_origin_client_path();
    // `shim` is only consumed on linux/macos where the shim is injected
    // via LD_PRELOAD / DYLD_INSERT_LIBRARIES.
    #[cfg_attr(
        not(any(target_os = "linux", target_os = "macos")),
        allow(unused_variables)
    )]
    let shim = ah_command_trace_e2e_tests::find_shim_path();
    let mut command = Command::new(helper);
    command
        .arg(origin_addr.to_string())
        .arg(origin_host)
        .arg(ca_cert_path)
        .arg(request_path)
        .env("AH_CMDTRACE_CONNECT_REDIRECTS", redirect_rule)
        .env_remove("AH_CMDTRACE_SOCKET")
        .env_remove("AH_CMDTRACE_LOG");

    #[cfg(target_os = "linux")]
    command.env("LD_PRELOAD", shim);

    #[cfg(target_os = "macos")]
    command.env("DYLD_INSERT_LIBRARIES", shim);

    timeout(CHILD_TIMEOUT, command.output())
        .await
        .expect("https_origin_client timed out")
        .expect("run https_origin_client")
}

async fn run_launcher_child(
    origin_addr: SocketAddr,
    origin_host: &str,
    upstream_ca_path: &std::path::Path,
    upstream_addr: SocketAddr,
    out_dir: &std::path::Path,
    request_path: &str,
) -> Output {
    let helper = https_origin_client_path();
    let proxy = llm_api_proxy_path();
    let shim = ah_command_trace_e2e_tests::find_shim_path();
    let mut command = Command::new(proxy);
    command
        .arg("raw-tls-mitm-launch")
        .arg("--origin")
        .arg(origin_addr.to_string())
        .arg("--out-dir")
        .arg(out_dir)
        .arg("--route")
        .arg(format!(
            "{origin_host}=https://localhost:{}",
            upstream_addr.port()
        ))
        .arg("--upstream-ca-cert")
        .arg(upstream_ca_path)
        .arg("--shim")
        .arg(shim)
        .arg("--inject-curl-ca")
        // TPWI M20: the plaintext writer is no longer on by default — it is
        // `monitoring.plaintext-artifacts`, whose declared default is off and which
        // this launcher used to enable unconditionally. This test asserts on the
        // artifacts below, so it asks for them; a third-party-grant session asking
        // the same thing is REFUSED with `plaintext_writer_forbidden`.
        .arg("--plaintext-artifacts")
        .arg("--")
        .arg(helper)
        .arg(origin_addr.to_string())
        .arg(origin_host)
        .arg("-")
        .arg(request_path);

    timeout(CHILD_TIMEOUT, command.output())
        .await
        .expect("raw-tls-mitm-launch timed out")
        .expect("run raw-tls-mitm-launch")
}

/// The Node child `run_launcher_node_child` starts under the launcher.
struct NodeChild<'a> {
    script: &'a std::path::Path,
    /// The path of the redirected provider request it makes.
    request_path: &'a str,
    /// Run with `AH_CMDTRACE_CONNECT_REDIRECT_FAIL_CLOSED` set on the launcher,
    /// and have the child check that `UNREDIRECTED_NODE_HOST` is refused.
    fail_closed: bool,
}

async fn run_launcher_node_child(
    origin_addr: SocketAddr,
    origin_host: &str,
    upstream_ca_path: &std::path::Path,
    upstream_addr: SocketAddr,
    out_dir: &std::path::Path,
    child: NodeChild<'_>,
) -> Output {
    let NodeChild {
        script: child_script,
        request_path,
        fail_closed,
    } = child;
    let proxy = llm_api_proxy_path();
    let node_shim = node_connect_shim_path();
    let mut command = Command::new(proxy);
    // Set on the launcher, as the matrix does, so the child inherits it.
    if fail_closed {
        command.env("AH_CMDTRACE_CONNECT_REDIRECT_FAIL_CLOSED", "1");
    } else {
        command.env_remove("AH_CMDTRACE_CONNECT_REDIRECT_FAIL_CLOSED");
    }
    command
        .arg("raw-tls-mitm-launch")
        .arg("--origin")
        .arg(origin_addr.to_string())
        .arg("--out-dir")
        .arg(out_dir)
        .arg("--route")
        .arg(format!(
            "{origin_host}=https://localhost:{}",
            upstream_addr.port()
        ))
        .arg("--upstream-ca-cert")
        .arg(upstream_ca_path)
        .arg("--node-connect-shim")
        .arg(node_shim)
        .arg("--inject-node-extra-ca")
        .arg("--")
        .arg("node")
        .arg(child_script)
        .arg(format!(
            "https://{origin_host}:{}{request_path}",
            origin_addr.port()
        ));
    if fail_closed {
        command.arg(UNREDIRECTED_NODE_HOST);
    }

    timeout(CHILD_TIMEOUT, command.output())
        .await
        .expect("raw-tls-mitm-launch node redirect timed out")
        .expect("run raw-tls-mitm-launch node redirect")
}

fn https_origin_client_path() -> PathBuf {
    if let Some(path) = std::env::var_os("CARGO_BIN_EXE_https_origin_client") {
        return PathBuf::from(path);
    }

    let exe = std::env::current_exe().expect("current test executable");
    let deps_dir = exe.parent().expect("test executable parent");
    let profile_dir = deps_dir.parent().expect("profile directory");
    let name = if cfg!(windows) {
        "https_origin_client.exe"
    } else {
        "https_origin_client"
    };
    profile_dir.join(name)
}

fn node_connect_shim_path() -> PathBuf {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    manifest_dir
        .parent()
        .expect("crate parent")
        .parent()
        .expect("repo root")
        .join("scripts/ah_node_connect_redirect.cjs")
}

/// Built for this run by the nextest setup script
/// (`scripts/build-workspace-binaries-for-tests.sh`): the binary belongs to
/// another package, which `cargo nextest run -p` of this crate would not
/// rebuild, so a target-directory lookup could hand back a stale build.
fn llm_api_proxy_path() -> PathBuf {
    ah_test_paths::require_workspace_binary("llm-api-proxy")
}

async fn capture_origin_connect(listener: TcpListener) -> Option<Vec<u8>> {
    let accept = async move {
        let (mut stream, _) = listener.accept().await.ok()?;
        let mut data = [0_u8; 64];
        let read = stream.read(&mut data).await.ok()?;
        Some(data[..read].to_vec())
    };

    timeout(ORIGIN_ACCEPT_TIMEOUT, accept).await.ok().flatten()
}

async fn start_upstream_https(
    ca: GeneratedCa,
    leaf: GeneratedServerCertificate,
) -> (SocketAddr, mpsc::Receiver<UpstreamObservedRequest>) {
    let tls_config = ServerConfig::builder_with_provider(Arc::new(aws_lc_rs::default_provider()))
        .with_safe_default_protocol_versions()
        .expect("upstream tls protocol versions")
        .with_no_client_auth()
        .with_single_cert(
            vec![
                CertificateDer::from(leaf.cert_der),
                CertificateDer::from(ca.cert_der),
            ],
            PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(leaf.key_der)),
        )
        .expect("upstream tls config");
    let acceptor = TlsAcceptor::from(Arc::new(tls_config));
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind upstream");
    let addr = listener.local_addr().expect("upstream addr");
    let (tx, rx) = mpsc::channel(1);

    tokio::spawn(async move {
        let (stream, _) = listener.accept().await.expect("accept upstream");
        let mut stream = acceptor.accept(stream).await.expect("upstream tls accept");
        let (request_head, body) = read_http_request(&mut stream).await;
        tx.send(UpstreamObservedRequest { request_head, body })
            .await
            .expect("send observed request");
        let body = br#"{"ok":true,"source":"shim-upstream"}"#;
        stream
            .write_all(
                format!(
                    "HTTP/1.1 201 Created\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                    body.len()
                )
                .as_bytes(),
            )
            .await
            .expect("write response head");
        stream.write_all(body).await.expect("write response body");
        stream.shutdown().await.expect("shutdown upstream stream");
    });

    (addr, rx)
}

async fn read_http_request<S>(stream: &mut S) -> (String, Vec<u8>)
where
    S: AsyncRead + Unpin,
{
    let mut buffer = Vec::new();
    let mut chunk = [0_u8; 4096];
    let header_end = loop {
        let read = stream.read(&mut chunk).await.expect("read request");
        assert_ne!(read, 0, "upstream request closed before headers");
        buffer.extend_from_slice(&chunk[..read]);
        if let Some(pos) = buffer.windows(4).position(|window| window == b"\r\n\r\n") {
            break pos;
        }
    };
    let request_head = String::from_utf8(buffer[..header_end].to_vec()).expect("request head utf8");
    let content_length = request_head
        .split("\r\n")
        .find_map(|line| {
            let (name, value) = line.split_once(':')?;
            name.eq_ignore_ascii_case("content-length")
                .then(|| value.trim().parse::<usize>().expect("content length"))
        })
        .unwrap_or(0);
    let body_start = header_end + 4;
    let mut body = buffer[body_start..].to_vec();
    if body.len() < content_length {
        let already_read = body.len();
        body.resize(content_length, 0);
        stream.read_exact(&mut body[already_read..]).await.expect("read request body");
    }
    body.truncate(content_length);
    (request_head, body)
}
