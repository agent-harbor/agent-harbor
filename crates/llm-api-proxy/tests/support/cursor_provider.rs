// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A simulated `api2.cursor.sh` for the Cursor tests of the remote LLM proxy
//! (`specs/Remote-LLM-Proxy-Cursor.md` § Verification, decisions Q45-Q46).
//!
//! One loopback HTTPS server (a throwaway CA and a `localhost` leaf) plays
//! Cursor's API host as `cursor-agent` 2026.10.14 uses it:
//!
//! - **API-key exchange**: `POST /auth/exchange_user_api_key` with a key as
//!   `Authorization: Bearer` and the body `{}`. A key the test accepted
//!   ([`CursorSim::add_api_key`]) answers `{"accessToken", "refreshToken"}`
//!   with a new unsigned JWT-shaped access token whose `exp` is
//!   [`CursorSim::start`]'s lifetime ahead; any other key `401`, as Cursor
//!   refuses it. A status can be injected for the next exchanges
//!   ([`CursorSim::fail_exchanges`]).
//! - **API**: every other request is Cursor's Connect RPC API. It is served
//!   only for an access token the simulator issued and whose `exp` has not
//!   passed, or for a login token the test accepted
//!   ([`CursorSim::add_login_token`]); else `401` with a Connect
//!   `unauthenticated` error. A served request is forwarded, streaming, to
//!   the Cursor backend when one is set ([`CursorSim::set_backend`], the
//!   `llm-api-proxy test-server`, which speaks Cursor's agent protocol for a
//!   real `cursor-agent`), else answered with an empty Connect message. The
//!   next served request can be answered `401` instead
//!   ([`CursorSim::force_401`]).
//!
//! Every exchange and request is recorded with the bearer it carried, so the
//! assertions are taken here, outside the code under test.
//!
//! Justification (test guidelines): a test must never present a key or token
//! to Cursor, and the real API cannot be made to expire tokens in seconds or
//! refuse a key on demand. Every key and token is a fake test value.

// Each test binary uses a different subset of the simulator.
#![allow(dead_code)]

use std::collections::HashSet;
use std::sync::Mutex;

use base64::Engine as _;

use crate::support::*;

/// What one exchange presented and got.
#[derive(Debug, Clone)]
pub struct ExchangeRecord {
    /// The bearer the exchange carried (the key).
    pub bearer: String,
    /// The status answered.
    pub status: u16,
    /// When it arrived.
    pub at: std::time::Instant,
}

/// What one API request presented and got.
#[derive(Debug, Clone)]
pub struct ApiRecord {
    pub method: String,
    pub path: String,
    /// The bearer the request carried (empty without one).
    pub bearer: String,
    pub status: u16,
}

#[derive(Default)]
struct State {
    lifetime_secs: i64,
    api_keys: HashSet<String>,
    login_tokens: HashSet<String>,
    /// Issued access tokens and their `exp`.
    issued: Vec<(String, i64)>,
    exchanges: Vec<ExchangeRecord>,
    requests: Vec<ApiRecord>,
    fail_exchanges: Option<u16>,
    force_401: usize,
    backend: Option<String>,
    serial: u64,
}

impl State {
    fn lock(state: &Arc<Mutex<State>>) -> std::sync::MutexGuard<'_, State> {
        state.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

/// The simulated `api2.cursor.sh` (module documentation).
pub struct CursorSim {
    pub addr: SocketAddr,
    pub ca_path: PathBuf,
    state: Arc<Mutex<State>>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for CursorSim {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// An unsigned JWT-shaped token with `claims`.
pub fn unsigned_jwt(claims: serde_json::Value) -> String {
    let encode = |value: serde_json::Value| {
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(value.to_string().as_bytes())
    };
    format!(
        "{}.{}.c2ltLXNpZ25hdHVyZQ",
        encode(serde_json::json!({ "alg": "none", "typ": "JWT" })),
        encode(claims)
    )
}

/// The `Authorization: Bearer` value of a request head, if any.
fn bearer_of(request: &ObservedRequest) -> String {
    request
        .header_values("authorization")
        .into_iter()
        .next()
        .map(|value| value.strip_prefix("Bearer ").unwrap_or(&value).trim().to_string())
        .unwrap_or_default()
}

impl CursorSim {
    /// Start the simulator; exchanged access tokens expire `lifetime` after
    /// they are issued.
    pub async fn start(dir: &Path, lifetime: Duration) -> Self {
        let ca = generate_ca("agent-harbor-test-cursor-provider-ca").expect("provider CA");
        let names = vec!["localhost".to_string(), "api2.cursor.sh".to_string()];
        let leaf =
            issue_server_certificate(&ca.cert_pem, &ca.key_pem, &names).expect("provider leaf");
        let ca_path = dir.join("cursor-provider-ca.pem");
        std::fs::write(&ca_path, ca.cert_pem.as_bytes()).expect("write provider CA");
        let tls = ServerConfig::builder_with_provider(Arc::new(aws_lc_rs::default_provider()))
            .with_safe_default_protocol_versions()
            .expect("provider TLS versions")
            .with_no_client_auth()
            .with_single_cert(
                vec![
                    CertificateDer::from(leaf.cert_der),
                    CertificateDer::from(ca.cert_der),
                ],
                PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(leaf.key_der)),
            )
            .expect("provider TLS config");
        let acceptor = TlsAcceptor::from(Arc::new(tls));
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind provider");
        let addr = listener.local_addr().expect("provider addr");
        let state = Arc::new(Mutex::new(State {
            lifetime_secs: i64::try_from(lifetime.as_secs()).expect("lifetime"),
            ..State::default()
        }));
        let shared = state.clone();
        let task = tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let acceptor = acceptor.clone();
                let state = shared.clone();
                tokio::spawn(async move {
                    if let Ok(mut stream) = acceptor.accept(stream).await {
                        Self::serve_one(&mut stream, &state).await;
                    }
                });
            }
        });
        Self {
            addr,
            ca_path,
            state,
            task,
        }
    }

    /// `serve-remote --route` arguments sending `api2.cursor.sh` here.
    pub fn route_args(&self) -> Vec<String> {
        vec![format!(
            "api2.cursor.sh=https://localhost:{}",
            self.addr.port()
        )]
    }

    /// Accept `key` at the exchange.
    pub fn add_api_key(&self, key: &str) {
        State::lock(&self.state).api_keys.insert(key.to_string());
    }

    /// Refuse `key` from now on (Cursor revoked it).
    pub fn revoke_api_key(&self, key: &str) {
        State::lock(&self.state).api_keys.remove(key);
    }

    /// Accept `token` as a login's access token on the API.
    pub fn add_login_token(&self, token: &str) {
        State::lock(&self.state).login_tokens.insert(token.to_string());
    }

    /// Answer every exchange with `status` (`None`: normally again).
    pub fn fail_exchanges(&self, status: Option<u16>) {
        State::lock(&self.state).fail_exchanges = status;
    }

    /// Answer the next `count` served API requests `401`.
    pub fn force_401(&self, count: usize) {
        State::lock(&self.state).force_401 = count;
    }

    /// Forward served API requests to `base_url` (`http://127.0.0.1:<port>`).
    pub fn set_backend(&self, base_url: &str) {
        State::lock(&self.state).backend = Some(base_url.trim_end_matches('/').to_string());
    }

    /// Every exchange so far.
    pub fn exchanges(&self) -> Vec<ExchangeRecord> {
        State::lock(&self.state).exchanges.clone()
    }

    /// Every API request so far.
    pub fn requests(&self) -> Vec<ApiRecord> {
        State::lock(&self.state).requests.clone()
    }

    /// Every access token the exchange issued so far.
    pub fn issued_tokens(&self) -> Vec<String> {
        State::lock(&self.state).issued.iter().map(|(token, _)| token.clone()).collect()
    }

    /// Whether `token` is an issued access token or an accepted login token
    /// that is still valid.
    fn token_valid(state: &State, token: &str) -> bool {
        let now = chrono::Utc::now().timestamp();
        state.login_tokens.contains(token)
            || state.issued.iter().any(|(issued, exp)| issued == token && *exp > now)
    }

    async fn serve_one<S>(stream: &mut S, state: &Arc<Mutex<State>>)
    where
        S: AsyncRead + AsyncWrite + Unpin,
    {
        let Some((head, body)) = read_request(stream).await else {
            return;
        };
        let observed = ObservedRequest {
            head: head.clone(),
            body: body.clone(),
        };
        let method = observed.request_line().split_whitespace().next().unwrap_or("").to_string();
        let target = observed.target().to_string();
        let path = target.split('?').next().unwrap_or("").to_string();
        let bearer = bearer_of(&observed);

        if method == "POST" && path == "/auth/exchange_user_api_key" {
            let (status, answer) = {
                let mut state = State::lock(state);
                let (status, answer) = if let Some(status) = state.fail_exchanges {
                    (
                        status,
                        serde_json::json!({ "error": "simulated failure" }).to_string(),
                    )
                } else if state.api_keys.contains(&bearer) {
                    state.serial += 1;
                    let exp = chrono::Utc::now().timestamp() + state.lifetime_secs;
                    let access = unsigned_jwt(serde_json::json!({
                        "sub": "sim-cursor-user",
                        "exp": exp,
                        "n": state.serial,
                    }));
                    state.issued.push((access.clone(), exp));
                    (
                        200,
                        serde_json::json!({
                            "accessToken": access,
                            "refreshToken": format!("sim-cursor-refresh-{}", state.serial),
                        })
                        .to_string(),
                    )
                } else {
                    (
                        401,
                        serde_json::json!({ "error": "invalid api key" }).to_string(),
                    )
                };
                state.exchanges.push(ExchangeRecord {
                    bearer: bearer.clone(),
                    status,
                    at: std::time::Instant::now(),
                });
                (status, answer)
            };
            Self::write(stream, status, "application/json", answer.as_bytes()).await;
            return;
        }

        let (status, backend) = {
            let mut state = State::lock(state);
            let status = if !Self::token_valid(&state, &bearer) {
                401
            } else if state.force_401 > 0 {
                state.force_401 -= 1;
                401
            } else {
                200
            };
            state.requests.push(ApiRecord {
                method: method.clone(),
                path: path.clone(),
                bearer: bearer.clone(),
                status,
            });
            (status, state.backend.clone())
        };
        if status == 401 {
            let error =
                serde_json::json!({ "code": "unauthenticated", "message": "invalid token" });
            Self::write(
                stream,
                401,
                "application/json",
                error.to_string().as_bytes(),
            )
            .await;
            return;
        }
        match backend {
            Some(backend) => Self::forward(stream, &backend, &observed, &method, &target).await,
            None => Self::write(stream, 200, "application/proto", b"").await,
        }
    }

    /// Forward a served request to the backend and stream its answer back
    /// (Cursor's agent run is a server stream that lasts the whole turn).
    async fn forward<S>(
        stream: &mut S,
        backend: &str,
        request: &ObservedRequest,
        method: &str,
        target: &str,
    ) where
        S: AsyncRead + AsyncWrite + Unpin,
    {
        use futures::StreamExt as _;
        let client = reqwest::Client::builder().no_proxy().build().expect("backend client");
        let mut outgoing = client.request(
            reqwest::Method::from_bytes(method.as_bytes()).expect("method"),
            format!("{backend}{target}"),
        );
        for line in request.head.lines().skip(1) {
            let Some((name, value)) = line.split_once(':') else {
                continue;
            };
            let name = name.trim();
            if [
                "host",
                "content-length",
                "connection",
                "transfer-encoding",
                "accept-encoding",
            ]
            .iter()
            .any(|skip| name.eq_ignore_ascii_case(skip))
            {
                continue;
            }
            outgoing = outgoing.header(name, value.trim());
        }
        let response = match outgoing.body(request.body.clone()).send().await {
            Ok(response) => response,
            Err(_) => {
                Self::write(stream, 502, "text/plain", b"backend unreachable").await;
                return;
            }
        };
        let mut head = format!("HTTP/1.1 {} X\r\n", response.status().as_u16());
        for (name, value) in response.headers() {
            if ["content-length", "connection", "transfer-encoding"]
                .iter()
                .any(|skip| name.as_str().eq_ignore_ascii_case(skip))
            {
                continue;
            }
            if let Ok(value) = value.to_str() {
                head.push_str(&format!("{name}: {value}\r\n"));
            }
        }
        // The body is delimited by the connection's close.
        head.push_str("connection: close\r\n\r\n");
        if stream.write_all(head.as_bytes()).await.is_err() {
            return;
        }
        let mut body = response.bytes_stream();
        while let Some(Ok(chunk)) = body.next().await {
            if stream.write_all(&chunk).await.is_err() || stream.flush().await.is_err() {
                return;
            }
        }
        let _ = stream.shutdown().await;
    }

    async fn write<S>(stream: &mut S, status: u16, content_type: &str, body: &[u8])
    where
        S: AsyncWrite + Unpin,
    {
        let head = format!(
            "HTTP/1.1 {status} X\r\ncontent-type: {content_type}\r\ncontent-length: {}\r\n\
             connection: close\r\n\r\n",
            body.len()
        );
        let _ = stream.write_all(head.as_bytes()).await;
        let _ = stream.write_all(body).await;
        let _ = stream.flush().await;
        let _ = stream.shutdown().await;
    }
}
