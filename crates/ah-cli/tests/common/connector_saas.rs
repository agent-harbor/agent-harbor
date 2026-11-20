// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! What the SaaS connector broker tests share (Department SaaS Connectors
//! M7d, M7e): a loopback HTTPS "SaaS API" that records what reaches it, the
//! Python stand-ins' interpreter, a scratch repository and the leak oracle.
//!
//! The mock is a stand-in for a provider's API: the claims under test are
//! which credential reaches the provider and through which route, which only a
//! receiver that records the requests it decodes can show. Its certificate is
//! from a test root that only the broker is told to trust
//! (`AH_CONNECTOR_BROKER_TEST_UPSTREAM_*`, llm-api-proxy's
//! `connector-broker-test-upstream` feature).

#![allow(dead_code)] // each test binary uses the part it needs

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use llm_api_proxy::mitm::{GeneratedCa, issue_server_certificate};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio_rustls::TlsAcceptor;
use tokio_rustls::rustls::ServerConfig;
use tokio_rustls::rustls::crypto::aws_lc_rs;
use tokio_rustls::rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};

/// One request the mock decoded.
#[derive(Clone, Debug)]
pub struct Recorded {
    pub method: String,
    pub target: String,
    pub authorization: Option<String>,
    /// The request head and its body (the `Content-Length` bytes).
    pub raw: Vec<u8>,
    pub body: Vec<u8>,
}

impl Recorded {
    /// The value of header `name` (case-insensitive), if the head has one.
    pub fn header(&self, name: &str) -> Option<String> {
        let head = String::from_utf8_lossy(&self.raw);
        let head = head.split("\r\n\r\n").next().unwrap_or_default().to_string();
        head.lines().skip(1).find_map(|line| {
            line.split_once(':')
                .filter(|(key, _)| key.eq_ignore_ascii_case(name))
                .map(|(_, value)| value.trim().to_string())
        })
    }
}

/// What the mock answers a request with, from its method and target: a status
/// and a JSON body.
pub type Responder = Arc<dyn Fn(&str, &str) -> (u16, String) + Send + Sync>;

/// One loopback TLS server answering for every API host it is started with,
/// recording every request it decodes and answering `200 {"ok":true}`, or
/// what its [`Responder`] says ([`MockSaas::start_with`]).
pub struct MockSaas {
    pub addr: SocketAddr,
    requests: Arc<Mutex<Vec<Recorded>>>,
}

impl MockSaas {
    pub async fn start(root: &GeneratedCa, hosts: &[&str]) -> Self {
        Self::start_with(
            root,
            hosts,
            Arc::new(|_: &str, _: &str| (200, r#"{"ok":true}"#.to_string())),
        )
        .await
    }

    /// [`MockSaas::start`], answering each request as `responder` says.
    pub async fn start_with(root: &GeneratedCa, hosts: &[&str], responder: Responder) -> Self {
        let leaf = issue_server_certificate(
            &root.cert_pem,
            &root.key_pem,
            &hosts.iter().map(|host| host.to_string()).collect::<Vec<_>>(),
        )
        .expect("issue the mock's certificate");
        let config = ServerConfig::builder_with_provider(Arc::new(aws_lc_rs::default_provider()))
            .with_safe_default_protocol_versions()
            .expect("protocol versions")
            .with_no_client_auth()
            .with_single_cert(
                vec![
                    CertificateDer::from(leaf.cert_der),
                    CertificateDer::from(root.cert_der.clone()),
                ],
                PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(leaf.key_der)),
            )
            .expect("mock TLS config");
        let acceptor = TlsAcceptor::from(Arc::new(config));
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind the mock");
        let addr = listener.local_addr().expect("mock address");
        let requests = Arc::new(Mutex::new(Vec::new()));
        let recorder = Arc::clone(&requests);
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let acceptor = acceptor.clone();
                let recorder = Arc::clone(&recorder);
                let responder = Arc::clone(&responder);
                tokio::spawn(async move {
                    let Ok(mut tls) = acceptor.accept(stream).await else {
                        return;
                    };
                    let mut raw = Vec::new();
                    let mut buffer = [0_u8; 8192];
                    while !raw.windows(4).any(|w| w == b"\r\n\r\n") {
                        match tls.read(&mut buffer).await {
                            Ok(0) | Err(_) => return,
                            Ok(n) => raw.extend_from_slice(&buffer[..n]),
                        }
                    }
                    let head_end =
                        raw.windows(4).position(|w| w == b"\r\n\r\n").unwrap_or(raw.len()) + 4;
                    let head = String::from_utf8_lossy(&raw[..head_end.min(raw.len())]).to_string();
                    let method = head.split_whitespace().next().unwrap_or_default().to_string();
                    let target = head.split_whitespace().nth(1).unwrap_or_default().to_string();
                    let header = |wanted: &str| {
                        head.lines().find_map(|line| {
                            line.split_once(':')
                                .filter(|(name, _)| name.eq_ignore_ascii_case(wanted))
                                .map(|(_, value)| value.trim().to_string())
                        })
                    };
                    let authorization = header("authorization");
                    // The body: what arrived with the head, then the rest of
                    // its Content-Length.
                    let length: usize =
                        header("content-length").and_then(|v| v.parse().ok()).unwrap_or(0);
                    while raw.len() < head_end + length {
                        match tls.read(&mut buffer).await {
                            Ok(0) | Err(_) => break,
                            Ok(n) => raw.extend_from_slice(&buffer[..n]),
                        }
                    }
                    let body = raw.get(head_end..).map(<[u8]>::to_vec).unwrap_or_default();
                    let (status, answer) = responder(&method, &target);
                    recorder.lock().unwrap().push(Recorded {
                        method,
                        target,
                        authorization,
                        raw,
                        body,
                    });
                    let response = format!(
                        "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\
                         connection: close\r\n\r\n{answer}",
                        answer.len()
                    );
                    let _ = tls.write_all(response.as_bytes()).await;
                    let _ = tls.shutdown().await;
                });
            }
        });
        Self { addr, requests }
    }

    pub fn requests(&self) -> Vec<Recorded> {
        self.requests.lock().unwrap().clone()
    }
}

/// The first `python3` on `PATH`, by absolute path: the stand-ins' shebang.
pub fn python3() -> PathBuf {
    std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
        .map(|dir| dir.join("python3"))
        .find(|path| path.is_file())
        .expect("python3 on PATH for the stand-in agent and connector")
}

pub fn write_script(path: &Path, body: &str) {
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::write(path, format!("#!{}\n{body}", python3().display())).expect("write a stand-in");
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).expect("chmod");
}

pub fn init_repo(root: &Path) {
    std::fs::create_dir_all(root).expect("create repo");
    let git = |args: &[&str]| {
        let status = Command::new("git")
            .args(args)
            .current_dir(root)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .expect("run git");
        assert!(status.success(), "git {args:?} failed");
    };
    git(&["init", "--quiet", "."]);
    git(&["config", "user.email", "test@example.invalid"]);
    git(&["config", "user.name", "Test"]);
    git(&["config", "core.hooksPath", "/dev/null"]);
    std::fs::write(root.join("README.md"), "scratch\n").expect("write");
    git(&["add", "-A"]);
    git(&["commit", "--quiet", "-m", "init"]);
}

pub fn now_unix() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).expect("clock").as_secs()
}

/// Whether `haystack` holds `secret` raw, in the encodings
/// `ah_credential_broker::contains_sentinel` knows (UTF-16LE, hex, base64),
/// or URL-encoded.
pub fn leaks(haystack: &[u8], secret: &str) -> bool {
    let url_encoded: String = secret
        .bytes()
        .map(|byte| match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                (byte as char).to_string()
            }
            _ => format!("%{byte:02X}"),
        })
        .collect();
    ah_credential_broker::contains_sentinel(haystack, secret)
        || haystack
            .windows(url_encoded.len())
            .any(|window| window == url_encoded.as_bytes())
}
