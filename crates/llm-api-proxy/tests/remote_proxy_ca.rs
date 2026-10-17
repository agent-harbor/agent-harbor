// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The remote proxy CA's name constraints hold against the TLS stacks agents
//! actually use: rustls (webpki), curl (OpenSSL) and Node.js.
//!
//! `specs/Remote-LLM-Proxy.md` § Key Integration Tests: "A certificate for a
//! host outside the name constraints, signed by the proxy CA, is rejected by
//! the agent's TLS stack."
//!
//! # Mocks
//!
//! Loopback TLS servers on `127.0.0.1` stand in for a provider host and for a
//! non-provider host (`www.example.com`, a documentation name). Each client
//! resolves the host name to the loopback server itself (rustls by dialing
//! the address with an explicit server name, curl with `--resolve`, Node.js
//! with `servername`). This is blast-radius containment: the test must never
//! reach a real provider or a real third-party site, and it needs servers
//! whose certificates it controls. Everything else is real: real CAs and
//! leaves, real handshakes, and the real client binaries.
//!
//! curl and Node.js are optional on a host; when one is missing its variant is
//! recorded through `ci_skip_tracker` (never silently passed) and the rustls
//! variant still runs.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;

use llm_api_proxy::mitm::{GeneratedCa, generate_ca, issue_server_certificate};
use llm_api_proxy::remote::ca as remote_ca;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::time::{Duration, timeout};
use tokio_rustls::rustls::{
    CertificateError, ClientConfig, Error as TlsError, RootCertStore, ServerConfig,
    crypto::aws_lc_rs,
    pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName},
};
use tokio_rustls::{TlsAcceptor, TlsConnector};

const IN_SCOPE_HOST: &str = "api.anthropic.com";
const OUT_OF_SCOPE_HOST: &str = "www.example.com";
const STEP_TIMEOUT: Duration = Duration::from_secs(30);

/// Per-test log file (AGENTS.md: every test writes a unique log; failures
/// name the file instead of flooding the console).
struct TestLog {
    path: PathBuf,
    file: std::fs::File,
}

impl TestLog {
    fn new(test: &str) -> Self {
        let dir = std::env::temp_dir().join("ah-remote-proxy-ca-tests");
        std::fs::create_dir_all(&dir).expect("create test log dir");
        let path = dir.join(format!("{test}-{}.log", std::process::id()));
        let file = std::fs::File::create(&path).expect("create test log");
        Self { path, file }
    }

    fn line(&mut self, text: impl AsRef<str>) {
        use std::io::Write as _;
        let _ = writeln!(self.file, "{}", text.as_ref());
    }

    /// Panic with the log location (and size) rather than its contents.
    fn fail(&mut self, message: impl AsRef<str>) -> ! {
        self.line(format!("FAILURE: {}", message.as_ref()));
        let size = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
        panic!(
            "{} (full log: {}, {size} bytes)",
            message.as_ref(),
            self.path.display()
        );
    }
}

/// A loopback HTTPS server presenting one leaf; it answers every request with
/// a fixed body naming the server, so a client that completes the handshake
/// proves it reached *this* server.
struct LeafServer {
    addr: SocketAddr,
    body: String,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for LeafServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn start_leaf_server(ca: &GeneratedCa, host: &str, label: &str) -> LeafServer {
    let leaf = issue_server_certificate(&ca.cert_pem, &ca.key_pem, &[host.to_string()])
        .expect("issue leaf");
    let tls_config = ServerConfig::builder_with_provider(Arc::new(aws_lc_rs::default_provider()))
        .with_safe_default_protocol_versions()
        .expect("server protocol versions")
        .with_no_client_auth()
        .with_single_cert(
            vec![CertificateDer::from(leaf.cert_der)],
            PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(leaf.key_der)),
        )
        .expect("server TLS config");
    let acceptor = TlsAcceptor::from(Arc::new(tls_config));
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind leaf server");
    let addr = listener.local_addr().expect("leaf server addr");
    let body = format!("served-by-{label}");
    let response_body = body.clone();
    let task = tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                return;
            };
            let acceptor = acceptor.clone();
            let body = response_body.clone();
            tokio::spawn(async move {
                // A rejected handshake is the expected outcome for the
                // out-of-scope cases; the client side asserts on it.
                let Ok(mut tls) = acceptor.accept(stream).await else {
                    return;
                };
                let mut head = Vec::new();
                let mut buf = [0_u8; 1024];
                while !head.windows(4).any(|w| w == b"\r\n\r\n") {
                    match tls.read(&mut buf).await {
                        Ok(0) | Err(_) => return,
                        Ok(n) => head.extend_from_slice(&buf[..n]),
                    }
                }
                let response = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: text/plain\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = tls.write_all(response.as_bytes()).await;
                let _ = tls.shutdown().await;
            });
        }
    });
    LeafServer { addr, body, task }
}

/// Outcome of one client attempt.
enum Outcome {
    /// Handshake completed; the response body.
    Accepted(String),
    /// The client rejected the server certificate; the stack's diagnostic.
    CertificateRejected(String),
    /// Anything else (connection, protocol or tool failure).
    OtherFailure(String),
}

impl std::fmt::Display for Outcome {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Outcome::Accepted(body) => write!(f, "accepted, body {body:?}"),
            Outcome::CertificateRejected(diagnostic) => {
                write!(f, "certificate rejected: {diagnostic:?}")
            }
            Outcome::OtherFailure(diagnostic) => write!(f, "other failure: {diagnostic:?}"),
        }
    }
}

async fn rustls_get(ca_pem: &str, host: &str, addr: SocketAddr) -> Outcome {
    let mut roots = RootCertStore::empty();
    let ca_der = rustls_pemfile::certs(&mut ca_pem.as_bytes())
        .next()
        .expect("one CA cert")
        .expect("parse CA cert");
    roots.add(ca_der).expect("trust CA");
    let config = ClientConfig::builder_with_provider(Arc::new(aws_lc_rs::default_provider()))
        .with_safe_default_protocol_versions()
        .expect("client protocol versions")
        .with_root_certificates(roots)
        .with_no_client_auth();
    let connector = TlsConnector::from(Arc::new(config));
    let tcp = match TcpStream::connect(addr).await {
        Ok(tcp) => tcp,
        Err(error) => return Outcome::OtherFailure(format!("connect: {error}")),
    };
    let server_name = ServerName::try_from(host.to_string()).expect("server name");
    let mut tls = match connector.connect(server_name, tcp).await {
        Ok(tls) => tls,
        Err(error) => {
            let tls_error = error.get_ref().and_then(|inner| inner.downcast_ref::<TlsError>());
            return match tls_error {
                Some(TlsError::InvalidCertificate(certificate_error)) => {
                    Outcome::CertificateRejected(match certificate_error {
                        CertificateError::Other(other) => format!("{other:?}"),
                        other => format!("{other:?}"),
                    })
                }
                _ => Outcome::OtherFailure(format!("handshake: {error:?}")),
            };
        }
    };
    let request = format!("GET / HTTP/1.1\r\nhost: {host}\r\nconnection: close\r\n\r\n");
    if let Err(error) = tls.write_all(request.as_bytes()).await {
        return Outcome::OtherFailure(format!("write: {error}"));
    }
    let mut response = Vec::new();
    // The server closes without close_notify in some paths; whatever was read
    // before that is the response.
    let _ = tls.read_to_end(&mut response).await;
    let response = String::from_utf8_lossy(&response).to_string();
    match response.split_once("\r\n\r\n") {
        Some((head, body)) if head.starts_with("HTTP/1.1 200") => {
            Outcome::Accepted(body.to_string())
        }
        _ => Outcome::OtherFailure(format!("unexpected response: {response:?}")),
    }
}

/// Run a client binary with a minimal environment: no proxy variables and no
/// inherited trust overrides (`SSL_CERT_FILE`, `NODE_EXTRA_CA_CERTS`, ...), so
/// the CA under test is the only extra root.
async fn run_client(program: &str, args: &[String]) -> std::io::Result<std::process::Output> {
    let mut command = tokio::process::Command::new(program);
    command
        .args(args)
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("HOME", std::env::temp_dir())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    match timeout(STEP_TIMEOUT, command.output()).await {
        Ok(result) => result,
        Err(_) => Err(std::io::Error::new(
            std::io::ErrorKind::TimedOut,
            format!("{program} timed out"),
        )),
    }
}

/// Whether `program` can be started at all; `None` means it is missing.
async fn tool_version(program: &str) -> Option<String> {
    let output = run_client(program, &["--version".to_string()]).await.ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).lines().next().unwrap_or("").to_string())
}

/// curl exit code 60: "Peer certificate cannot be authenticated with known CA
/// certificates" (<https://curl.se/libcurl/c/libcurl-errors.html>,
/// `CURLE_PEER_FAILED_VERIFICATION`).
const CURL_PEER_FAILED_VERIFICATION: i32 = 60;

async fn curl_get(ca_path: &Path, host: &str, addr: SocketAddr) -> Outcome {
    let args = vec![
        "--silent".to_string(),
        "--show-error".to_string(),
        "--noproxy".to_string(),
        "*".to_string(),
        "--max-time".to_string(),
        "20".to_string(),
        "--cacert".to_string(),
        ca_path.display().to_string(),
        "--resolve".to_string(),
        format!("{host}:{}:127.0.0.1", addr.port()),
        format!("https://{host}:{}/", addr.port()),
    ];
    match run_client("curl", &args).await {
        Ok(output) => {
            let stderr = String::from_utf8_lossy(&output.stderr).to_string();
            match output.status.code() {
                Some(0) => Outcome::Accepted(String::from_utf8_lossy(&output.stdout).to_string()),
                Some(CURL_PEER_FAILED_VERIFICATION) => Outcome::CertificateRejected(stderr),
                code => Outcome::OtherFailure(format!("curl exit {code:?}: {stderr}")),
            }
        }
        Err(error) => Outcome::OtherFailure(format!("run curl: {error}")),
    }
}

/// Node.js client: `ca` replaces the bundled roots, `servername` sets SNI and
/// the name `checkServerIdentity` verifies
/// (<https://nodejs.org/api/tls.html#tlsconnectoptions-callback>).
const NODE_CLIENT: &str = r#"
const https = require('https');
const fs = require('fs');
const [host, port, caPath] = process.argv.slice(1);
const request = https.request({
  host: '127.0.0.1', port: Number(port), servername: host, path: '/', method: 'GET',
  headers: { host }, ca: fs.readFileSync(caPath), agent: false, timeout: 20000,
}, (response) => {
  let body = '';
  response.setEncoding('utf8');
  response.on('data', (chunk) => { body += chunk; });
  response.on('end', () => {
    process.stdout.write(JSON.stringify({ ok: true, status: response.statusCode, body }));
  });
});
request.on('timeout', () => request.destroy(new Error('timeout')));
request.on('error', (error) => {
  process.stdout.write(JSON.stringify({ ok: false, code: error.code || null, message: error.message }));
});
request.end();
"#;

/// The verify-error codes Node.js reports for certificate failures: OpenSSL
/// `X509_V_ERR_*` names, Node's own host-name check, and `UNSPECIFIED`, the
/// code Node assigns to an X.509 verification error it has no name for — which
/// includes the name-constraint violations (Node's
/// `GetValidationErrorCode` in `src/crypto/crypto_common.cc`); the message
/// then carries OpenSSL's text.
fn is_node_certificate_error(code: &str) -> bool {
    code == "UNSPECIFIED"
        || code.contains("VIOLATION")
        || code.contains("CERT")
        || code.contains("SIGNATURE")
        || code.contains("ISSUER")
        || code == "ERR_TLS_CERT_ALTNAME_INVALID"
}

async fn node_get(ca_path: &Path, host: &str, addr: SocketAddr) -> Outcome {
    let args = vec![
        "-e".to_string(),
        NODE_CLIENT.to_string(),
        host.to_string(),
        addr.port().to_string(),
        ca_path.display().to_string(),
    ];
    let output = match run_client("node", &args).await {
        Ok(output) => output,
        Err(error) => return Outcome::OtherFailure(format!("run node: {error}")),
    };
    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    let parsed: serde_json::Value = match serde_json::from_str(&stdout) {
        Ok(value) => value,
        Err(_) => {
            return Outcome::OtherFailure(format!(
                "node output not JSON: {stdout:?}; stderr: {}",
                String::from_utf8_lossy(&output.stderr)
            ));
        }
    };
    if parsed["ok"] == true && parsed["status"] == 200 {
        return Outcome::Accepted(parsed["body"].as_str().unwrap_or_default().to_string());
    }
    let code = parsed["code"].as_str().unwrap_or_default().to_string();
    let message = parsed["message"].as_str().unwrap_or_default().to_string();
    if is_node_certificate_error(&code) {
        Outcome::CertificateRejected(format!("{code}: {message}"))
    } else {
        Outcome::OtherFailure(format!("{code}: {message}"))
    }
}

/// Which client stack performs an attempt.
#[derive(Debug, Clone, Copy)]
enum Stack {
    Rustls,
    Curl,
    Node,
}

struct Trust<'a> {
    label: &'a str,
    pem: &'a str,
    path: &'a Path,
}

async fn attempt(stack: Stack, trust: &Trust<'_>, host: &str, addr: SocketAddr) -> Outcome {
    match stack {
        Stack::Rustls => rustls_get(trust.pem, host, addr).await,
        Stack::Curl => curl_get(trust.path, host, addr).await,
        Stack::Node => node_get(trust.path, host, addr).await,
    }
}

/// Whether a stack's rejection names the name-constraint check, as opposed to
/// some other certificate failure (unknown issuer, bad host name, ...).
fn names_constraint_violation(stack: Stack, diagnostic: &str) -> bool {
    let lower = diagnostic.to_ascii_lowercase();
    match stack {
        // webpki: `Error::NameConstraintViolation`.
        Stack::Rustls => diagnostic.contains("NameConstraintViolation"),
        // OpenSSL: "permitted subtree violation" / "excluded subtree violation"
        // (X509_V_ERR_PERMITTED_VIOLATION / X509_V_ERR_EXCLUDED_VIOLATION).
        Stack::Curl | Stack::Node => {
            lower.contains("subtree violation")
                || lower.contains("subtree_violation")
                || lower.contains("permitted_violation")
                || lower.contains("excluded_violation")
                || lower.contains("name constraint")
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn remote_proxy_ca_out_of_scope_leaf_rejected_by_agent_tls_stacks() {
    let mut log = TestLog::new("remote_proxy_ca_out_of_scope_leaf_rejected_by_agent_tls_stacks");
    let dir = tempfile::tempdir().expect("tempdir");

    // The name-constrained CA under test, and an unconstrained throwaway CA
    // for the negative control.
    let constrained = remote_ca::generate("remote-proxy-ca-stack-test", &[]).expect("generate CA");
    let unconstrained = generate_ca("remote-proxy-ca-stack-test-unconstrained").expect("CA");
    let inspected = remote_ca::inspect(&constrained.cert_pem).expect("inspect constrained CA");
    remote_ca::require_name_constrained(&inspected, &[]).expect("constrained CA is constrained");
    assert!(
        ah_domain_types::remote_proxy_intercept_hosts().contains(&IN_SCOPE_HOST),
        "{IN_SCOPE_HOST} must be an intercepted host for this test to mean anything"
    );
    assert!(!ah_domain_types::remote_proxy_intercept_hosts().contains(&OUT_OF_SCOPE_HOST));

    let constrained_path = dir.path().join("constrained-ca.pem");
    let unconstrained_path = dir.path().join("unconstrained-ca.pem");
    std::fs::write(&constrained_path, &constrained.cert_pem).expect("write CA");
    std::fs::write(&unconstrained_path, &unconstrained.cert_pem).expect("write CA");
    let constrained_trust = Trust {
        label: "constrained CA",
        pem: &constrained.cert_pem,
        path: &constrained_path,
    };
    let unconstrained_trust = Trust {
        label: "unconstrained CA",
        pem: &unconstrained.cert_pem,
        path: &unconstrained_path,
    };

    let in_scope = start_leaf_server(&constrained, IN_SCOPE_HOST, "constrained-in-scope").await;
    let out_of_scope =
        start_leaf_server(&constrained, OUT_OF_SCOPE_HOST, "constrained-out-of-scope").await;
    let control = start_leaf_server(
        &unconstrained,
        OUT_OF_SCOPE_HOST,
        "unconstrained-out-of-scope",
    )
    .await;

    let mut stacks = vec![Stack::Rustls];
    for (stack, program) in [(Stack::Curl, "curl"), (Stack::Node, "node")] {
        match tool_version(program).await {
            Some(version) => {
                log.line(format!("{program}: {version}"));
                stacks.push(stack);
            }
            None => {
                let reason = format!(
                    "{program} is not available on PATH; the {program} variant of the \
                     name-constraint check did not run (the rustls variant did)"
                );
                log.line(&reason);
                ci_skip_tracker::record_skipped_test(
                    &format!(
                        "remote_proxy_ca_out_of_scope_leaf_rejected_by_agent_tls_stacks::{program}"
                    ),
                    &reason,
                );
            }
        }
    }

    for stack in stacks {
        // In-scope leaf under the constrained CA: accepted, and the body
        // proves the client reached the server, so the trust setup works.
        let outcome = attempt(stack, &constrained_trust, IN_SCOPE_HOST, in_scope.addr).await;
        log.line(format!(
            "{stack:?} {} {IN_SCOPE_HOST}: {outcome}",
            constrained_trust.label
        ));
        match &outcome {
            Outcome::Accepted(body) if *body == in_scope.body => {}
            other => log.fail(format!(
                "{stack:?}: in-scope leaf must be accepted, got {other}"
            )),
        }

        // Out-of-scope leaf under the constrained CA: rejected as a
        // certificate failure that names the constraint.
        let outcome = attempt(
            stack,
            &constrained_trust,
            OUT_OF_SCOPE_HOST,
            out_of_scope.addr,
        )
        .await;
        log.line(format!(
            "{stack:?} {} {OUT_OF_SCOPE_HOST}: {outcome}",
            constrained_trust.label
        ));
        match &outcome {
            Outcome::CertificateRejected(diagnostic)
                if names_constraint_violation(stack, diagnostic) => {}
            other => log.fail(format!(
                "{stack:?}: out-of-scope leaf must be rejected by the name constraint, got {other}"
            )),
        }

        // Negative control: the same out-of-scope name under an
        // unconstrained CA is accepted, so the rejection above comes from the
        // constraint and not from the name or the server.
        let outcome = attempt(stack, &unconstrained_trust, OUT_OF_SCOPE_HOST, control.addr).await;
        log.line(format!(
            "{stack:?} {} {OUT_OF_SCOPE_HOST}: {outcome}",
            unconstrained_trust.label
        ));
        match &outcome {
            Outcome::Accepted(body) if *body == control.body => {}
            other => log.fail(format!(
                "{stack:?}: out-of-scope leaf under an unconstrained CA must be accepted, got {other}"
            )),
        }
    }
}
