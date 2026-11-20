// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A real HTTPS server behind a throwaway certificate authority, for the tests
//! that prove a client trusts a server's `ca_cert_file`
//! (feature `test-tls`; never part of a production build).
//!
//! No mock is involved: [`TestTlsServer`] listens on a loopback socket, speaks
//! TLS through rustls with a leaf certificate (IP SAN 127.0.0.1) issued by a
//! root created per server, and the client under test performs a genuine
//! handshake. A client that does not trust the root fails exactly as it would
//! against a hub with an internal CA; one that does succeeds. By default each
//! accepted TLS connection is answered with one canned HTTP/1.1 response; a
//! test that needs another protocol on top of TLS (a WebSocket upgrade) passes
//! its own connection handler to [`TestTlsServer::start_with`].
//!
//! The root of each server is distinct, so a test that registers the CA of one
//! server cannot make a second server trusted by accident.

use std::future::Future;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use rcgen::{BasicConstraints, CertificateParams, DnType, IsCa, KeyPair, KeyUsagePurpose, SanType};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio_rustls::server::TlsStream;

/// One HTTPS listener with its own throwaway CA.
pub struct TestTlsServer {
    /// `https://127.0.0.1:<port>`: the address clients are given.
    pub url: String,
    /// The PEM of the root a client must trust to verify this server.
    pub ca_pem: String,
    /// Handshakes that completed (a client that refuses the certificate never
    /// completes one).
    pub handshakes: Arc<AtomicUsize>,
    addr: SocketAddr,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for TestTlsServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl TestTlsServer {
    /// A server that answers every request with `200` and the JSON `body`.
    pub async fn start(body: &'static str) -> Self {
        Self::start_with(move |mut tls| async move {
            // Read the request head; the canned answer does not depend on it.
            let mut buffer = [0u8; 8192];
            let mut seen = Vec::new();
            while !seen.windows(4).any(|window| window == b"\r\n\r\n") {
                match tls.read(&mut buffer).await {
                    Ok(0) | Err(_) => return,
                    Ok(read) => seen.extend_from_slice(&buffer[..read]),
                }
            }
            let response = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\n\
                 content-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = tls.write_all(response.as_bytes()).await;
            let _ = tls.shutdown().await;
        })
        .await
    }

    /// A server that hands each established TLS connection to `handler`.
    pub async fn start_with<H, F>(handler: H) -> Self
    where
        H: Fn(TlsStream<TcpStream>) -> F + Send + Sync + 'static,
        F: Future<Output = ()> + Send + 'static,
    {
        let (ca_pem, chain, key) = issue_chain();
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let mut config = rustls::ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .expect("TLS versions")
            .with_no_client_auth()
            .with_single_cert(chain, key)
            .expect("TLS server configuration");
        config.alpn_protocols = vec![b"http/1.1".to_vec()];
        let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(config));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("local address");
        let handshakes = Arc::new(AtomicUsize::new(0));
        let counter = handshakes.clone();
        let handler = Arc::new(handler);
        let task = tokio::spawn(async move {
            loop {
                let Ok((tcp, _)) = listener.accept().await else {
                    return;
                };
                let acceptor = acceptor.clone();
                let counter = counter.clone();
                let handler = handler.clone();
                tokio::spawn(async move {
                    let Ok(tls) = acceptor.accept(tcp).await else {
                        return;
                    };
                    counter.fetch_add(1, Ordering::SeqCst);
                    handler(tls).await;
                });
            }
        });
        Self {
            url: format!("https://127.0.0.1:{}", addr.port()),
            ca_pem,
            handshakes,
            addr,
            task,
        }
    }

    /// The PEM of a fresh throwaway root (no server), for parser tests.
    pub fn pem_for_tests() -> String {
        issue_chain().0
    }

    /// The `host:port` of the listener.
    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    /// Write the root to `dir/<name>.crt`, the way `ah login --bootstrap-token`
    /// stores a pinned CA (`ca_cert_file`), and return the path.
    pub fn write_ca_file(&self, dir: &Path, name: &str) -> PathBuf {
        let path = dir.join(format!("{name}.crt"));
        std::fs::write(&path, &self.ca_pem).expect("write the CA file");
        path
    }

    /// Trust this server's CA the way the CLI and daemon do when they load a
    /// catalog entry with a `ca_cert_file`: write it to `dir` and sync the
    /// entry (this server's address) into the registry.
    pub fn register_catalog_ca(&self, dir: &Path, name: &str) {
        let path = self.write_ca_file(dir, name);
        super::sync_catalog_entry(&[self.url.as_str()], Some(&path));
        assert!(super::has_server_ca(&self.url), "the CA must be registered");
    }

    /// The same address with a `wss`/`ws` scheme of this server (`wss://...`).
    pub fn wss_url(&self) -> String {
        self.url.replacen("https://", "wss://", 1)
    }
}

/// A root, and a chain (leaf, then root) for 127.0.0.1 with its key.
fn issue_chain() -> (
    String,
    Vec<rustls::pki_types::CertificateDer<'static>>,
    rustls::pki_types::PrivateKeyDer<'static>,
) {
    let root_key = KeyPair::generate().expect("root key");
    let mut root_params = CertificateParams::new(Vec::<String>::new()).expect("root params");
    root_params.distinguished_name.push(DnType::CommonName, "ah test root");
    root_params.is_ca = IsCa::Ca(BasicConstraints::Constrained(0));
    root_params.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
    let root = root_params.self_signed(&root_key).expect("root certificate");

    let leaf_key = KeyPair::generate().expect("leaf key");
    let mut leaf_params = CertificateParams::new(Vec::<String>::new()).expect("leaf params");
    leaf_params.distinguished_name.push(DnType::CommonName, "ah test hub");
    leaf_params.subject_alt_names = vec![SanType::IpAddress(std::net::IpAddr::V4(
        std::net::Ipv4Addr::LOCALHOST,
    ))];
    let leaf = leaf_params.signed_by(&leaf_key, &root, &root_key).expect("leaf certificate");

    (
        root.pem(),
        vec![leaf.der().clone(), root.der().clone()],
        rustls::pki_types::PrivateKeyDer::Pkcs8(leaf_key.serialize_der().into()),
    )
}

/// The check every client of a configured server must pass, run against `call`
/// (which makes the client under test contact the address it is given, ignoring
/// how the exchange turns out: `body`, the canned answer, need not be what the
/// client expects).
///
/// 1. A server whose CA is NOT in the catalog: the client's TLS handshake is
///    refused, so the server completes none.
/// 2. After the CA is registered the way the CLI and daemon register a catalog
///    entry's `ca_cert_file` ([`TestTlsServer::register_catalog_ca`]), the same
///    client code completes a handshake with that server.
/// 3. A second server with another root is still refused: the CA widened trust
///    for its own address only.
///
/// Asserting on completed handshakes keeps the check about the one thing the CA
/// decides, independent of the client's own response handling.
pub async fn assert_trusts_catalog_ca<F, Fut>(body: &'static str, call: F)
where
    F: Fn(String) -> Fut,
    Fut: Future<Output = ()>,
{
    let trusted = TestTlsServer::start(body).await;
    let other = TestTlsServer::start(body).await;
    let dir = tempfile::tempdir().expect("temporary directory");

    call(trusted.url.clone()).await;
    assert_eq!(
        trusted.handshakes.load(Ordering::SeqCst),
        0,
        "without a ca_cert_file the client must refuse the server's certificate"
    );

    trusted.register_catalog_ca(dir.path(), "hub");
    call(trusted.url.clone()).await;
    assert!(
        trusted.handshakes.load(Ordering::SeqCst) >= 1,
        "with the server's ca_cert_file registered the client must complete the TLS handshake"
    );

    call(other.url.clone()).await;
    assert_eq!(
        other.handshakes.load(Ordering::SeqCst),
        0,
        "a registered CA must not make another server trusted"
    );
}
