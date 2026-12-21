// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! HTTPS for the hub's REST listener from a certificate directory
//! (`ah server start --rest-tls-dir`, `specs/CLI/server.md` § "OPTIONS (REST
//! TLS and first-start init)", milestone M7).
//!
//! The directory holds the files [`crate::tls_internal`] writes, or the same
//! two files supplied by the operator: `server-chain.crt` (the server
//! certificate, then any intermediates) and `server.key`.
//!
//! * [`TlsDirSource::open`] refuses to start on a missing or unparsable file,
//!   a key that is not owned by the server's user or is readable by anyone
//!   else (mode wider than `0600`), and a key that does not belong to the
//!   certificate.
//! * [`TlsDirSource::current`] re-reads both files when either one's
//!   modification time changed, so a renewed certificate (the appliance's
//!   renewal timer, an operator replacing the files) is served without a
//!   restart. A replacement that fails the same checks is logged and the
//!   previous certificate keeps serving: a bad renewal must not take the hub
//!   down.
//! * [`serve_tls`] is the accept loop. axum 0.7's `serve` takes a plain TCP
//!   listener only, so each connection is accepted, handshaken and handed to
//!   hyper here, with the peer address attached as `ConnectInfo` exactly as
//!   `into_make_service_with_connect_info::<SocketAddr>()` does for plain
//!   HTTP (the remote LLM-proxy routes decide on it, decision Q29).
//!
//! References: rustls <https://docs.rs/rustls/0.23>, the axum TLS example
//! <https://github.com/tokio-rs/axum/tree/axum-v0.7.9/examples/low-level-rustls>.

use std::fs;
use std::io;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use anyhow::{Context, Result, bail};
use axum::Router;
use axum::body::Body;
use axum::extract::connect_info::ConnectInfo;
use hyper::body::Incoming;
use hyper_util::rt::{TokioExecutor, TokioIo};
use hyper_util::server::conn::auto::Builder as ConnectionBuilder;
use rustls::ServerConfig;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use rustls::sign::CertifiedKey;
use tokio::net::TcpListener;
use tokio::task::JoinSet;
use tokio_rustls::TlsAcceptor;
use tower::Service;
use tracing::{debug, error, info, warn};

use crate::tls_internal::{SERVER_CHAIN_FILE, SERVER_KEY_FILE};

/// The header [`serve_tls`] sets on every request that arrived on its own TLS
/// listener. The rest of the server reads it through [`arrived_over_tls`] to
/// treat the request as HTTPS (the LLM-proxy token channel check, the WebUI
/// cookie's `Secure` attribute). A client cannot forge it: [`serve_tls`]
/// overwrites it, and [`strip_tls_marker`] removes it from every request on a
/// plain listener.
pub const TLS_MARKER_HEADER: &str = "x-ah-direct-tls";

/// Whether the request reached this process over its own TLS listener.
pub fn arrived_over_tls(headers: &hyper::HeaderMap) -> bool {
    headers.contains_key(TLS_MARKER_HEADER)
}

/// Middleware for the plain listeners: drop a client-supplied marker.
pub async fn strip_tls_marker(
    mut request: hyper::Request<Body>,
    next: axum::middleware::Next,
) -> axum::response::Response {
    request.headers_mut().remove(TLS_MARKER_HEADER);
    next.run(request).await
}

/// How long a client may take to finish the TLS handshake before the
/// connection is dropped.
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);

/// How long open connections get to finish after the shutdown signal.
const DRAIN_TIMEOUT: Duration = Duration::from_secs(10);

/// The modification times of the two files a configuration was built from.
type Stamp = ((SystemTime, u64, u64), (SystemTime, u64, u64));

struct Loaded {
    stamp: Stamp,
    config: Arc<ServerConfig>,
}

/// The certificate directory and the configuration built from it.
pub struct TlsDirSource {
    chain_path: PathBuf,
    key_path: PathBuf,
    loaded: Mutex<Loaded>,
}

impl TlsDirSource {
    /// Load `<dir>/server-chain.crt` and `<dir>/server.key`, applying every
    /// check. The error names the file and the reason.
    pub fn open(dir: &Path) -> Result<Self> {
        let chain_path = dir.join(SERVER_CHAIN_FILE);
        let key_path = dir.join(SERVER_KEY_FILE);
        let (stamp, config) = load(&chain_path, &key_path)?;
        Ok(Self {
            chain_path,
            key_path,
            loaded: Mutex::new(Loaded { stamp, config }),
        })
    }

    /// The configuration to handshake a new connection with. Re-reads the
    /// files first when either modification time moved; see the module
    /// documentation for what a failed re-read does.
    pub fn current(&self) -> Arc<ServerConfig> {
        let mut loaded = self.loaded.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        match stamp_of(&self.chain_path, &self.key_path) {
            Ok(stamp) if stamp != loaded.stamp => {
                // The stamp moves on even when the new files are bad, so a
                // broken renewal is reported once, not on every connection.
                loaded.stamp = stamp;
                match load(&self.chain_path, &self.key_path) {
                    Ok((stamp, config)) => {
                        info!(chain = %self.chain_path.display(), "REST TLS certificate reloaded");
                        loaded.stamp = stamp;
                        loaded.config = config;
                    }
                    Err(error) => warn!(
                        error = format!("{error:#}"),
                        "REST TLS files changed but are not usable; keeping the previous certificate"
                    ),
                }
            }
            Ok(_) => {}
            Err(error) => {
                debug!(%error, "cannot stat the REST TLS files; keeping the current certificate")
            }
        }
        loaded.config.clone()
    }
}

/// Modification time, size and inode of each file: an atomic rename of a new
/// file changes the inode even when the clock did not move, and a rewrite of
/// the same length within one timestamp tick still changes the time.
fn stamp_of(chain: &Path, key: &Path) -> io::Result<Stamp> {
    fn one(path: &Path) -> io::Result<(SystemTime, u64, u64)> {
        let metadata = fs::metadata(path)?;
        #[cfg(unix)]
        let inode = std::os::unix::fs::MetadataExt::ino(&metadata);
        #[cfg(not(unix))]
        let inode = 0;
        Ok((metadata.modified()?, metadata.len(), inode))
    }
    Ok((one(chain)?, one(key)?))
}

fn load(chain_path: &Path, key_path: &Path) -> Result<(Stamp, Arc<ServerConfig>)> {
    let stamp = stamp_of(chain_path, key_path)
        .with_context(|| format!("stat {} and {}", chain_path.display(), key_path.display()))?;

    let chain_pem = fs::read(chain_path)
        .with_context(|| format!("read the certificate chain {}", chain_path.display()))?;
    let chain: Vec<CertificateDer<'static>> = rustls_pemfile::certs(&mut chain_pem.as_slice())
        .collect::<Result<_, _>>()
        .with_context(|| format!("parse the certificate chain {}", chain_path.display()))?;
    if chain.is_empty() {
        bail!("{} holds no certificate", chain_path.display());
    }

    let key_pem = read_checked_key(key_path)?;
    let key: PrivateKeyDer<'static> = rustls_pemfile::private_key(&mut key_pem.as_slice())
        .with_context(|| format!("parse the key {}", key_path.display()))?
        .with_context(|| format!("{} holds no private key", key_path.display()))?;

    let signing_key = rustls::crypto::ring::sign::any_supported_type(&key)
        .with_context(|| format!("{} is not a usable private key", key_path.display()))?;
    let certified = CertifiedKey::new(chain.clone(), signing_key);
    certified.keys_match().with_context(|| {
        format!(
            "the key {} does not belong to the certificate in {}",
            key_path.display(),
            chain_path.display()
        )
    })?;

    let mut config =
        ServerConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
            .with_safe_default_protocol_versions()
            .context("select the TLS protocol versions")?
            .with_no_client_auth()
            .with_single_cert(chain, key)
            .context("build the TLS configuration")?;
    config.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
    Ok((stamp, Arc::new(config)))
}

/// Read the key through one open handle and check that same handle: owned by
/// the user the server runs as and readable by nobody else (no group, other or
/// execute bit). Checking the handle that is read closes the window between a
/// path check and a later open.
#[cfg(unix)]
fn read_checked_key(path: &Path) -> Result<Vec<u8>> {
    use std::io::Read as _;
    use std::os::unix::fs::MetadataExt as _;
    let mut file =
        fs::File::open(path).with_context(|| format!("read the key {}", path.display()))?;
    let metadata = file.metadata().with_context(|| format!("stat the key {}", path.display()))?;
    if !metadata.is_file() {
        bail!("the key {} is not a regular file", path.display());
    }
    // SAFETY: geteuid has no preconditions and cannot fail.
    let euid = unsafe { libc::geteuid() };
    if metadata.uid() != euid {
        bail!(
            "the key {} is owned by uid {}, not by the server's user (uid {euid}); a mounted \
             key must be owned by that user",
            path.display(),
            metadata.uid()
        );
    }
    let mode = metadata.mode() & 0o7777;
    if mode & 0o177 != 0 {
        bail!(
            "the key {} has mode {mode:04o}; it must be 0600 or narrower",
            path.display()
        );
    }
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)
        .with_context(|| format!("read the key {}", path.display()))?;
    Ok(bytes)
}

#[cfg(not(unix))]
fn read_checked_key(path: &Path) -> Result<Vec<u8>> {
    fs::read(path).with_context(|| format!("read the key {}", path.display()))
}

/// Where [`serve_tls`] takes the TLS configuration for each new connection.
pub trait ServerTlsSource: Send + Sync {
    fn current(&self) -> Arc<ServerConfig>;
}

impl ServerTlsSource for TlsDirSource {
    fn current(&self) -> Arc<ServerConfig> {
        TlsDirSource::current(self)
    }
}

/// A TLS configuration that does not change while the process runs: a hub
/// replica's internal listener (FHA-M9 G2), which requires a client
/// certificate of the deployment's internal CA.
pub struct FixedServerTls(pub Arc<ServerConfig>);

impl ServerTlsSource for FixedServerTls {
    fn current(&self) -> Arc<ServerConfig> {
        self.0.clone()
    }
}

/// Accept connections on `listener` over TLS and serve `app` on them until
/// `shutdown` completes, then give open connections a few seconds to finish.
pub async fn serve_tls<F>(
    listener: TcpListener,
    app: Router,
    tls: Arc<dyn ServerTlsSource>,
    tcp_nodelay: bool,
    shutdown: F,
) -> io::Result<()>
where
    F: std::future::Future<Output = ()> + Send + 'static,
{
    let (close_tx, close_rx) = tokio::sync::watch::channel(false);
    let mut connections = JoinSet::new();
    tokio::pin!(shutdown);
    loop {
        // Reap finished connections so the set does not grow with traffic.
        while connections.try_join_next().is_some() {}
        let (stream, peer) = tokio::select! {
            () = &mut shutdown => break,
            accepted = listener.accept() => match accepted {
                Ok(accepted) => accepted,
                Err(error) => {
                    // EMFILE and friends: back off instead of spinning.
                    error!(%error, "REST TLS accept failed");
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    continue;
                }
            },
        };
        if tcp_nodelay {
            let _ = stream.set_nodelay(true);
        }
        let acceptor = TlsAcceptor::from(tls.current());
        let app = app.clone().layer(axum::Extension(ConnectInfo::<SocketAddr>(peer)));
        let mut close_rx = close_rx.clone();
        connections.spawn(async move {
            let tls_stream =
                match tokio::time::timeout(HANDSHAKE_TIMEOUT, acceptor.accept(stream)).await {
                    Ok(Ok(tls_stream)) => tls_stream,
                    Ok(Err(error)) => {
                        debug!(%peer, %error, "TLS handshake failed");
                        return;
                    }
                    Err(_) => {
                        debug!(%peer, "TLS handshake timed out");
                        return;
                    }
                };
            let service = hyper::service::service_fn(move |request: hyper::Request<Incoming>| {
                let mut app = app.clone();
                async move {
                    let mut request = request.map(Body::new);
                    request.headers_mut().insert(
                        TLS_MARKER_HEADER,
                        hyper::header::HeaderValue::from_static("1"),
                    );
                    app.call(request).await
                }
            });
            let builder = ConnectionBuilder::new(TokioExecutor::new());
            let connection =
                builder.serve_connection_with_upgrades(TokioIo::new(tls_stream), service);
            tokio::pin!(connection);
            let outcome = tokio::select! {
                outcome = connection.as_mut() => outcome,
                _ = close_rx.changed() => {
                    connection.as_mut().graceful_shutdown();
                    connection.as_mut().await
                }
            };
            if let Err(error) = outcome {
                debug!(%peer, %error, "REST TLS connection ended with an error");
            }
        });
    }
    let _ = close_tx.send(true);
    let drained = tokio::time::timeout(DRAIN_TIMEOUT, async {
        while connections.join_next().await.is_some() {}
    })
    .await;
    if drained.is_err() {
        connections.abort_all();
    }
    Ok(())
}

// Unix only: the tests check the files' Unix modes and owner.
#[cfg(all(test, unix))]
mod tests {
    //! Real certificates from `ensure_internal_tls`, a real listener and a
    //! real HTTPS client; nothing is mocked. The "owned by another user" check
    //! cannot be exercised without root and is covered by reading the code.
    use super::*;
    use crate::tls_internal::{ROOT_CA_CERT_FILE, ensure_internal_tls};
    use std::os::unix::fs::PermissionsExt as _;

    fn issue(dir: &Path, sans: &[&str]) {
        let sans: Vec<String> = sans.iter().map(|s| (*s).to_string()).collect();
        ensure_internal_tls(dir, &sans).unwrap();
    }

    fn client(dir: &Path) -> reqwest::Client {
        let root = fs::read(dir.join(ROOT_CA_CERT_FILE)).unwrap();
        reqwest::Client::builder()
            .tls_built_in_root_certs(false)
            .add_root_certificate(reqwest::Certificate::from_pem(&root).unwrap())
            .no_proxy()
            .build()
            .unwrap()
    }

    async fn start(
        dir: &Path,
    ) -> (
        SocketAddr,
        Arc<TlsDirSource>,
        tokio::sync::oneshot::Sender<()>,
        tokio::task::JoinHandle<io::Result<()>>,
    ) {
        let source = Arc::new(TlsDirSource::open(dir).unwrap());
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let app = Router::new()
            .route(
                "/tls",
                axum::routing::get(|headers: hyper::HeaderMap| async move {
                    arrived_over_tls(&headers).to_string()
                }),
            )
            .route(
                "/who",
                axum::routing::get(|ConnectInfo(peer): ConnectInfo<SocketAddr>| async move {
                    peer.ip().to_string()
                }),
            );
        let (stop_tx, stop_rx) = tokio::sync::oneshot::channel::<()>();
        let task = tokio::spawn(serve_tls(listener, app, source.clone(), true, async move {
            let _ = stop_rx.await;
        }));
        (addr, source, stop_tx, task)
    }

    fn touch_later(path: &Path) {
        let file = fs::OpenOptions::new().write(true).open(path).unwrap();
        file.set_modified(SystemTime::now() + Duration::from_secs(30)).unwrap();
    }

    #[tokio::test]
    async fn serves_https_with_the_peer_address_and_stops_on_shutdown() {
        let dir = tempfile::tempdir().unwrap();
        issue(dir.path(), &["127.0.0.1", "localhost"]);
        let (addr, _source, stop, task) = start(dir.path()).await;

        let body = client(dir.path())
            .get(format!("https://localhost:{}/who", addr.port()))
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        assert_eq!(
            body, "127.0.0.1",
            "the handler sees the TCP peer, not a proxy"
        );

        // The marker is set on the TLS listener, even over a forged value, and
        // the server-side checks that read it accept the request as HTTPS.
        let marked = client(dir.path())
            .get(format!("https://localhost:{}/tls", addr.port()))
            .header(TLS_MARKER_HEADER, "0")
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        assert_eq!(marked, "true");

        // A client that does not trust the hub's CA is refused.
        let other = tempfile::tempdir().unwrap();
        issue(other.path(), &["localhost"]);
        assert!(
            client(other.path())
                .get(format!("https://localhost:{}/who", addr.port()))
                .send()
                .await
                .is_err()
        );

        stop.send(()).unwrap();
        tokio::time::timeout(Duration::from_secs(15), task)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
    }

    #[test]
    fn refuses_missing_wide_and_foreign_files() {
        let dir = tempfile::tempdir().unwrap();
        issue(dir.path(), &["localhost"]);
        TlsDirSource::open(dir.path()).expect("the generated directory is accepted");

        // A key anyone in the group can read.
        let key = dir.path().join(SERVER_KEY_FILE);
        fs::set_permissions(&key, fs::Permissions::from_mode(0o640)).unwrap();
        let error = format!("{:#}", TlsDirSource::open(dir.path()).err().unwrap());
        assert!(error.contains("0640") && error.contains("0600"), "{error}");
        fs::set_permissions(&key, fs::Permissions::from_mode(0o600)).unwrap();

        // A key of another certificate.
        let other = tempfile::tempdir().unwrap();
        issue(other.path(), &["localhost"]);
        let kept = fs::read(&key).unwrap();
        fs::write(&key, fs::read(other.path().join(SERVER_KEY_FILE)).unwrap()).unwrap();
        let error = format!("{:#}", TlsDirSource::open(dir.path()).err().unwrap());
        assert!(error.contains("does not belong"), "{error}");
        fs::write(&key, kept).unwrap();

        // Garbage in the chain, then an empty one, then a missing one.
        let chain = dir.path().join(SERVER_CHAIN_FILE);
        let good_chain = fs::read(&chain).unwrap();
        fs::write(&chain, b"not a certificate").unwrap();
        let error = format!("{:#}", TlsDirSource::open(dir.path()).err().unwrap());
        assert!(error.contains("holds no certificate"), "{error}");
        fs::remove_file(&chain).unwrap();
        let error = format!("{:#}", TlsDirSource::open(dir.path()).err().unwrap());
        assert!(error.contains(SERVER_CHAIN_FILE), "{error}");
        fs::write(&chain, good_chain).unwrap();

        // A missing key, and an empty directory.
        fs::remove_file(&key).unwrap();
        let error = format!("{:#}", TlsDirSource::open(dir.path()).err().unwrap());
        assert!(error.contains(SERVER_KEY_FILE), "{error}");
        let empty = tempfile::tempdir().unwrap();
        assert!(TlsDirSource::open(empty.path()).is_err());
    }

    #[tokio::test]
    async fn picks_up_replaced_files_and_survives_a_bad_replacement() {
        let dir = tempfile::tempdir().unwrap();
        issue(dir.path(), &["localhost"]);
        let (addr, source, stop, task) = start(dir.path()).await;
        let before = source.current();
        assert!(
            Arc::ptr_eq(&before, &source.current()),
            "unchanged files are not re-read"
        );

        // Renewal: a certificate for another name, same root.
        let chain = dir.path().join(SERVER_CHAIN_FILE);
        let key = dir.path().join(SERVER_KEY_FILE);
        fs::remove_file(dir.path().join("server.sans")).unwrap();
        issue(dir.path(), &["localhost", "renewed.test"]);
        touch_later(&chain);
        touch_later(&key);
        let after = source.current();
        assert!(
            !Arc::ptr_eq(&before, &after),
            "a changed modification time reloads"
        );

        // The running listener now presents the renewed certificate.
        let renewed = client(dir.path())
            .get(format!("https://localhost:{}/who", addr.port()))
            .send()
            .await
            .unwrap();
        assert!(renewed.status().is_success());

        // A broken replacement keeps the previous certificate serving.
        fs::write(&chain, b"garbage").unwrap();
        touch_later(&chain);
        assert!(Arc::ptr_eq(&after, &source.current()));
        let still = client(dir.path())
            .get(format!("https://localhost:{}/who", addr.port()))
            .send()
            .await
            .unwrap();
        assert!(still.status().is_success());

        stop.send(()).unwrap();
        tokio::time::timeout(Duration::from_secs(15), task)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
    }

    #[tokio::test]
    async fn a_plain_listener_strips_a_forged_marker_and_the_checks_honour_the_real_one() {
        let app = Router::new()
            .route(
                "/tls",
                axum::routing::get(|headers: hyper::HeaderMap| async move {
                    arrived_over_tls(&headers).to_string()
                }),
            )
            .layer(axum::middleware::from_fn(strip_tls_marker));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move { axum::serve(listener, app).await });
        let body = reqwest::Client::new()
            .get(format!("http://127.0.0.1:{port}/tls"))
            .header(TLS_MARKER_HEADER, "1")
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        assert_eq!(
            body, "false",
            "a client cannot claim TLS on a plain listener"
        );

        // The two server-side readers of the fact.
        let mut tls = hyper::HeaderMap::new();
        tls.insert(
            TLS_MARKER_HEADER,
            hyper::header::HeaderValue::from_static("1"),
        );
        let remote: SocketAddr = "198.51.100.7:5000".parse().unwrap();
        assert!(
            crate::handlers::llm_proxy::require_token_channel(Some(remote), &tls, false).is_ok()
        );
        assert!(
            crate::handlers::llm_proxy::require_token_channel(
                Some(remote),
                &hyper::HeaderMap::new(),
                false
            )
            .is_err()
        );
        assert!(crate::webui_session::request_origin(Some(remote.ip()), &tls, &[]).https);
        assert!(
            !crate::webui_session::request_origin(Some(remote.ip()), &hyper::HeaderMap::new(), &[])
                .https
        );
    }
}
