// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The `serve-remote` listener's bounds (`specs/LLM-Request-Capture.md`
//! § "Remote proxy service", "Listener bounds"): unauthenticated connections
//! are capped and must finish their handshake and request head quickly, a
//! device's open requests are capped, and a token rejected at revalidation
//! closes the connections open under it.
//!
//! The listener runs in-process ([`RemoteProxyServer`]) so each test can set
//! small [`ListenerLimits`] and a scripted [`DeviceTokenVerifier`]; the
//! sockets, TLS and HTTP are real. The verifier is scripted because these
//! tests need a token that is accepted from a cache while the source of truth
//! already says revoked; the server verifier's own cache bypass is covered in
//! `src/remote/server_verifier.rs`.

#[path = "support/remote_proxy.rs"]
mod support;

use std::collections::HashMap;
use std::sync::atomic::AtomicBool;

use futures::future::BoxFuture;
use llm_api_proxy::admin::AdminAuth;
use llm_api_proxy::remote::{
    AccountSelection, CaptureSessionLimits, DeviceIdentity, DeviceTokenVerifier, InjectionError,
    LimitBook, ListenerLimits, RemoteProxyConfig, RemoteProxyServer, SelectedCredential,
    SelectionRequest, TokenRejection, TokenVerdict, UpstreamCredential, UpstreamCredentialSource,
    VerifierError,
};
use support::*;

const OTHER_TOKEN: &str = "ahpx_test_valid_device_token_0003";
const OTHER_DEVICE_ID: &str = "test-device-2";

/// Accepts [`VALID_TOKEN`] and [`OTHER_TOKEN`] on the ordinary path, as a
/// verifier answering from its positive cache would; a fresh verification
/// answers revoked once `revoked` is set.
#[derive(Default)]
struct ScriptedVerifier {
    revoked: AtomicBool,
    fresh_asks: AtomicUsize,
}

impl ScriptedVerifier {
    fn devices() -> HashMap<&'static str, &'static str> {
        HashMap::from([(VALID_TOKEN, DEVICE_ID), (OTHER_TOKEN, OTHER_DEVICE_ID)])
    }
}

impl DeviceTokenVerifier for ScriptedVerifier {
    fn verify<'a>(
        &'a self,
        token: &'a DeviceToken,
    ) -> BoxFuture<'a, Result<TokenVerdict, VerifierError>> {
        Box::pin(async move {
            Ok(match Self::devices().get(token.expose()) {
                Some(device_id) => TokenVerdict::Accepted(DeviceIdentity {
                    device_id: (*device_id).to_string(),
                }),
                None => TokenVerdict::Rejected(TokenRejection::Unknown),
            })
        })
    }

    fn verify_fresh<'a>(
        &'a self,
        token: &'a DeviceToken,
    ) -> BoxFuture<'a, Result<TokenVerdict, VerifierError>> {
        Box::pin(async move {
            self.fresh_asks.fetch_add(1, Ordering::SeqCst);
            if self.revoked.load(Ordering::SeqCst) {
                return Ok(TokenVerdict::Rejected(TokenRejection::Revoked));
            }
            self.verify(token).await
        })
    }
}

/// No account resolves: these tests never reach an upstream.
struct NoCredentials;

impl UpstreamCredentialSource for NoCredentials {
    fn resolve<'a>(
        &'a self,
        _selection: &'a AccountSelection,
    ) -> BoxFuture<'a, Result<UpstreamCredential, InjectionError>> {
        Box::pin(async { Err(no_account()) })
    }

    fn select<'a>(
        &'a self,
        _request: &'a SelectionRequest,
        _book: &'a LimitBook,
    ) -> BoxFuture<'a, Result<SelectedCredential, InjectionError>> {
        Box::pin(async { Err(no_account()) })
    }
}

fn no_account() -> InjectionError {
    InjectionError::AccountNotFound {
        agent: "claude".to_string(),
        account: "none".to_string(),
    }
}

/// A listener running in-process, stopped when dropped.
struct Listener {
    addr: SocketAddr,
    ca_pem: String,
    task: tokio::task::JoinHandle<()>,
    _dir: tempfile::TempDir,
}

impl Drop for Listener {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn start(
    limits: ListenerLimits,
    verifier: Arc<ScriptedVerifier>,
    token_revalidate_interval: Option<Duration>,
) -> Listener {
    let dir = tempfile::tempdir().expect("tempdir");
    let state_dir = dir.path().join("state");
    std::fs::create_dir(&state_dir).expect("state dir");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&state_dir, std::fs::Permissions::from_mode(0o700))
            .expect("state dir mode");
    }
    let server = RemoteProxyServer::bind(RemoteProxyConfig {
        listen_addr: "127.0.0.1:0".parse().expect("address"),
        state_dir: state_dir.clone(),
        ca_key_store: None,
        ca_key_credential: None,
        public_names: vec![PUBLIC_NAME.parse().expect("public name")],
        route_overrides: Vec::new(),
        upstream_ca_cert_path: None,
        verifier,
        credentials: Arc::new(NoCredentials),
        capture_session_limits: CaptureSessionLimits::default(),
        ca_watch_interval: None,
        token_revalidate_interval,
        admin: Arc::new(AdminAuth::disabled()),
        admin_listen: None,
        limits,
    })
    .await
    .expect("bind the listener");
    let addr = server.local_addr().expect("address");
    let ca_pem = std::fs::read_to_string(state_dir.join("ca.pem")).expect("ca.pem");
    let task = tokio::spawn(async move {
        let _ = server.run().await;
    });
    Listener {
        addr,
        ca_pem,
        task,
        _dir: dir,
    }
}

/// An authenticated request whose announced body never comes: it stays open
/// (and authenticated) until the listener closes it or its deadline passes.
fn held_request(token: &str) -> String {
    format!(
        "POST /.well-known/agent-harbor/capture-sessions HTTP/1.1\r\nHost: {PUBLIC_NAME}\r\n\
         Proxy-Authorization: {}\r\ncontent-type: application/json\r\ncontent-length: 100\r\n\r\n",
        bearer(token)
    )
}

/// Whether the peer closes `stream` within `within` (EOF or a reset), as
/// opposed to keeping it open.
async fn closed_within<S>(stream: &mut S, within: Duration) -> bool
where
    S: AsyncRead + Unpin,
{
    let mut buffer = [0_u8; 4096];
    let deadline = tokio::time::Instant::now() + within;
    loop {
        match tokio::time::timeout_at(deadline, stream.read(&mut buffer)).await {
            Err(_) => return false,
            Ok(Ok(0) | Err(_)) => return true,
            Ok(Ok(_)) => continue,
        }
    }
}

/// Connections that have not authenticated are capped: past the bound a new
/// connection is closed at accept instead of being held through a TLS
/// handshake deadline. Freeing a slot admits a connection again (the
/// negative control).
#[tokio::test(flavor = "multi_thread")]
async fn unauthenticated_connections_past_the_bound_are_closed_at_accept() {
    let mut log = TestLog::new("unauthenticated_connections_past_the_bound");
    let limits = ListenerLimits {
        max_pre_auth_connections: 2,
        tls_handshake_timeout: Duration::from_secs(60),
        ..ListenerLimits::default()
    };
    let listener = start(limits, Arc::default(), None).await;
    // Two silent connections take both slots.
    let idle_one = TcpStream::connect(listener.addr).await.expect("connect");
    let mut idle_two = TcpStream::connect(listener.addr).await.expect("connect");
    sleep(Duration::from_millis(300)).await;
    // Anti-vacuity: a connection holding a slot is kept open.
    log.check(
        !closed_within(&mut idle_two, Duration::from_millis(500)).await,
        "a connection within the bound is kept open while it handshakes",
    );
    let mut over = TcpStream::connect(listener.addr).await.expect("connect");
    log.check(
        closed_within(&mut over, Duration::from_secs(5)).await,
        "a connection past the bound is closed at once",
    );
    drop(idle_one);
    sleep(Duration::from_millis(300)).await;
    let response = fetch(
        listener.addr,
        &listener.ca_pem,
        &get("/.well-known/agent-harbor/proxy-ca.pem", None),
    )
    .await;
    log.check(
        response.status == 200,
        "a connection is admitted once a slot is free",
    );
}

/// A connection that handshakes and then sends its request head slowly is
/// answered `408` at the head deadline, well before the request deadline.
#[tokio::test(flavor = "multi_thread")]
async fn a_slow_unauthenticated_request_head_is_closed_at_its_deadline() {
    let mut log = TestLog::new("slow_unauthenticated_request_head");
    let limits = ListenerLimits {
        request_head_timeout: Duration::from_millis(500),
        request_read_timeout: Duration::from_secs(60),
        ..ListenerLimits::default()
    };
    let listener = start(limits, Arc::default(), None).await;
    let mut tls = listener_tls(listener.addr, &listener.ca_pem).await.expect("TLS");
    tls.write_all(b"POST /.well-known/agent-harbor/capture-sessions HTTP/1.1\r\n")
        .await
        .expect("write a partial head");
    tls.flush().await.expect("flush");
    let mut answer = Vec::new();
    let read = timeout(Duration::from_secs(10), tls.read_to_end(&mut answer)).await;
    log.line(format!("answer: {:?}", String::from_utf8_lossy(&answer)));
    log.check(
        read.is_ok(),
        "the connection is closed at the head deadline",
    );
    log.check(
        answer.starts_with(b"HTTP/1.1 408"),
        "the unfinished head is answered 408",
    );
    // The default deadlines stay short for unauthenticated peers.
    let defaults = ListenerLimits::default();
    log.check(
        defaults.tls_handshake_timeout <= Duration::from_secs(10)
            && defaults.request_head_timeout <= Duration::from_secs(10),
        "the default handshake and head deadlines are at most 10 s",
    );
}

/// One device holds at most its bound of open authenticated requests; the
/// next is refused `503` on its head. Another device is unaffected (the
/// negative control), and the device's slot comes back when a request ends.
#[tokio::test(flavor = "multi_thread")]
async fn a_device_past_its_open_request_bound_is_refused() {
    let mut log = TestLog::new("device_past_its_open_request_bound");
    let limits = ListenerLimits {
        max_open_requests_per_device: 2,
        ..ListenerLimits::default()
    };
    let listener = start(limits, Arc::default(), None).await;
    let mut held = Vec::new();
    for _ in 0..2 {
        let mut tls = listener_tls(listener.addr, &listener.ca_pem).await.expect("TLS");
        tls.write_all(held_request(VALID_TOKEN).as_bytes()).await.expect("write");
        tls.flush().await.expect("flush");
        held.push(tls);
    }
    sleep(Duration::from_millis(300)).await;
    // Anti-vacuity: the held requests are open, not refused.
    log.check(
        !closed_within(&mut held[1], Duration::from_millis(300)).await,
        "the device's requests within its bound stay open",
    );
    let mut over = listener_tls(listener.addr, &listener.ca_pem).await.expect("TLS");
    let response = exchange(&mut over, held_request(VALID_TOKEN).as_bytes()).await;
    log.line(format!(
        "over the bound: {} {}",
        response.status,
        response.body_text()
    ));
    log.check(
        response.status == 503,
        "the device's next request is refused 503",
    );
    log.check(
        error_code(&response) == "remote_proxy_too_many_open_requests",
        "the refusal names the open-request bound",
    );

    let mut other = listener_tls(listener.addr, &listener.ca_pem).await.expect("TLS");
    other.write_all(held_request(OTHER_TOKEN).as_bytes()).await.expect("write");
    other.flush().await.expect("flush");
    log.check(
        !closed_within(&mut other, Duration::from_millis(500)).await,
        "another device's request is admitted",
    );

    drop(held.pop());
    sleep(Duration::from_millis(300)).await;
    let mut again = listener_tls(listener.addr, &listener.ca_pem).await.expect("TLS");
    again.write_all(held_request(VALID_TOKEN).as_bytes()).await.expect("write");
    again.flush().await.expect("flush");
    log.check(
        !closed_within(&mut again, Duration::from_millis(500)).await,
        "the device is admitted again once one of its requests ended",
    );
}

/// Revalidation asks the verifier past its cache: an open connection whose
/// token is revoked is closed at the next revalidation, though the ordinary
/// (cached) verification still accepts the token. Before the revocation the
/// connection outlives several revalidations (the negative control).
#[tokio::test(flavor = "multi_thread")]
async fn revalidation_closes_the_open_connections_of_a_revoked_token() {
    let mut log = TestLog::new("revalidation_closes_open_connections");
    let verifier = Arc::new(ScriptedVerifier::default());
    let interval = Duration::from_millis(200);
    let listener = start(ListenerLimits::default(), verifier.clone(), Some(interval)).await;
    let mut tls = listener_tls(listener.addr, &listener.ca_pem).await.expect("TLS");
    tls.write_all(held_request(VALID_TOKEN).as_bytes()).await.expect("write");
    tls.flush().await.expect("flush");
    log.check(
        !closed_within(&mut tls, 5 * interval).await,
        "an accepted token's connection survives revalidation",
    );
    log.check(
        verifier.fresh_asks.load(Ordering::SeqCst) > 0,
        "revalidation asked the verifier past its cache",
    );

    verifier.revoked.store(true, Ordering::SeqCst);
    log.check(
        closed_within(&mut tls, Duration::from_secs(5)).await,
        "the revoked token's open connection is closed at the next revalidation",
    );
}
