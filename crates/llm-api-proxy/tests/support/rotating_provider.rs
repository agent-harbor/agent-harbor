// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A simulated provider whose subscription logins rotate their refresh token
//! on every refresh, with reuse detection, for the held-login tests
//! (`specs/Remote-LLM-Proxy.md` § Planned Changes, "Verification").
//!
//! One loopback HTTPS server (a throwaway CA and a `localhost` leaf) plays
//! both login shapes the remote proxy holds:
//!
//! - **Codex style**: `POST /oauth/token` with a JSON
//!   `{client_id, grant_type: "refresh_token", refresh_token}` grant, as
//!   `auth.openai.com` takes it. Access and id tokens are unsigned JWT-shaped
//!   tokens whose `exp` the proxy reads. A retired refresh token answers
//!   `401 {"error": {"code": "refresh_token_reused"}}`.
//! - **Grok style**: `GET /.well-known/openid-configuration` naming
//!   `https://auth.x.ai/oauth2/token`, and `POST /oauth2/token` with a
//!   form-encoded grant, as `auth.x.ai` takes it. A retired refresh token
//!   answers `400 {"error": "invalid_grant"}` (xAI does not name reuse).
//! - **Inference**: every other path is a model request (`/backend-api/...`
//!   is Codex's ChatGPT backend, anything else Grok's API). It answers `200`
//!   only for an access token the simulator issued, whose family is not
//!   revoked and whose `exp` has not passed; else `401`.
//!
//! Every refresh retires the presented token and issues a new pair; presenting
//! a retired one revokes the whole family, as the real providers do
//! (RFC 9700 §4.14.2). Access tokens live `REFRESH_WINDOW + lifetime`, so the
//! proxy (which refreshes inside the agents' 300-second window) refreshes
//! every `lifetime`. Failures are injected per style for the next grant:
//! `invalid_grant`, a `5xx`, a hang before or after the grant is processed
//! (the proxy is killed while it waits), or an answer withheld until the test
//! releases it.
//!
//! Justification (test guidelines): the real token endpoints cannot be driven
//! to reuse detection, a `5xx` or a hang on demand, and a test must never
//! present a token to a real provider. Every token is a fake test value.

// Each test binary uses a different subset of the simulator.
#![allow(dead_code)]

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Mutex;

use base64::Engine as _;

use crate::support::*;

/// The agents' proactive refresh window (Codex's five minutes, Grok's
/// `GROK_AUTH_EARLY_INVALIDATION_SECS`).
pub const REFRESH_WINDOW_SECS: i64 = 300;
/// Codex's OAuth client id, which the Codex-style endpoint requires.
pub const CODEX_CLIENT_ID: &str = "app_EMoamEEZ73f0CkXaXp7hrann";
/// The client id of the simulated Grok logins.
pub const GROK_CLIENT_ID: &str = "fake-grok-client";
/// The ChatGPT account id of the simulated Codex logins.
pub const CHATGPT_ACCOUNT_ID: &str = "fake-chatgpt-account-id";

/// Which login shape a family or request belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Style {
    Codex,
    Grok,
}

/// A failure injected into the next refresh grant of a style.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Inject {
    /// `400 invalid_grant`; nothing rotates.
    InvalidGrant,
    /// `500`; nothing rotates.
    ServerError,
    /// The answer never comes; nothing rotates.
    HangBeforeProcessing,
    /// The token rotates, then the answer never comes.
    HangAfterProcessing,
    /// The token rotates, and the answer is withheld until
    /// [`RotatingProviderSim::release_answers`].
    HoldAnswer,
}

/// One refresh grant the simulator received.
#[derive(Debug, Clone)]
pub struct GrantRecord {
    pub style: Style,
    pub family: Option<usize>,
    /// The refresh token presented (a fake test value; logged as the spec's
    /// simulator requires).
    pub presented: String,
    pub outcome: &'static str,
    pub at: std::time::Instant,
}

/// One inference request the simulator received.
#[derive(Debug, Clone)]
pub struct InferenceRecord {
    pub style: Style,
    pub authorization: String,
    pub chatgpt_account_id: Option<String>,
    pub status: u16,
    /// The access token's generation within its family, and the family's
    /// newest generation when the request arrived.
    pub generation: Option<(usize, usize)>,
}

/// A login as the simulator issued it (the proxy host stores it).
#[derive(Debug, Clone)]
pub struct IssuedLogin {
    pub family: usize,
    pub access_token: String,
    pub id_token: String,
    pub refresh_token: String,
    pub expires_in: i64,
}

impl IssuedLogin {
    /// The Codex `auth.json` of this login.
    pub fn codex_auth_json(&self) -> serde_json::Value {
        serde_json::json!({
            "auth_mode": "chatgpt",
            "OPENAI_API_KEY": null,
            "tokens": {
                "id_token": self.id_token,
                "access_token": self.access_token,
                "refresh_token": self.refresh_token,
                "account_id": CHATGPT_ACCOUNT_ID,
            },
            "last_refresh": chrono::Utc::now().to_rfc3339(),
        })
    }

    /// The `grok login` `auth.json` of this login.
    pub fn grok_auth_json(&self) -> serde_json::Value {
        let expires = chrono::Utc::now() + chrono::Duration::seconds(self.expires_in);
        serde_json::json!({
            format!("https://auth.x.ai::{GROK_CLIENT_ID}"): {
                "auth_mode": "oidc",
                "key": self.access_token,
                "refresh_token": self.refresh_token,
                "expires_at": expires.to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
                "create_time": chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
                "oidc_issuer": "https://auth.x.ai",
                "oidc_client_id": GROK_CLIENT_ID,
            }
        })
    }

    /// The token answer of this login, as a refresh would return it.
    pub fn token_answer(&self, style: Style) -> serde_json::Value {
        match style {
            Style::Codex => serde_json::json!({
                "id_token": self.id_token,
                "access_token": self.access_token,
                "refresh_token": self.refresh_token,
            }),
            Style::Grok => serde_json::json!({
                "access_token": self.access_token,
                "refresh_token": self.refresh_token,
                "expires_in": self.expires_in,
            }),
        }
    }
}

struct Family {
    style: Style,
    current_refresh: String,
    retired: HashSet<String>,
    revoked: bool,
    /// Access token -> (generation, expiry as UNIX seconds).
    access: HashMap<String, (usize, i64)>,
    generation: usize,
}

#[derive(Default)]
struct State {
    families: Vec<Family>,
    grants: Vec<GrantRecord>,
    inferences: Vec<InferenceRecord>,
    inject: HashMap<Style, VecDeque<Inject>>,
    force_401: HashMap<Style, usize>,
    /// Every token ever issued (to scan device-side bytes for).
    issued: Vec<String>,
    hung: usize,
    /// Whether the answers withheld by [`Inject::HoldAnswer`] may be sent.
    answers_released: bool,
    lifetime_secs: i64,
    serial: usize,
}

/// The simulator.
pub struct RotatingProviderSim {
    pub addr: SocketAddr,
    pub ca_path: PathBuf,
    state: Arc<Mutex<State>>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for RotatingProviderSim {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn b64(value: &serde_json::Value) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(value.to_string().as_bytes())
}

impl State {
    fn lock(state: &Mutex<State>) -> std::sync::MutexGuard<'_, State> {
        state.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Issue the next pair of `family`.
    fn issue(&mut self, family: usize) -> IssuedLogin {
        self.serial += 1;
        let serial = self.serial;
        let expires_in = REFRESH_WINDOW_SECS + self.lifetime_secs;
        let exp = chrono::Utc::now().timestamp() + expires_in;
        let entry = &mut self.families[family];
        entry.generation += 1;
        let generation = entry.generation;
        let (access_token, id_token, refresh_token) = match entry.style {
            Style::Codex => {
                let header = b64(&serde_json::json!({ "alg": "none" }));
                let access = format!(
                    "{header}.{}.sim-signature",
                    b64(
                        &serde_json::json!({ "exp": exp, "jti": format!("codex-at-{family}-{generation}-{serial}") })
                    )
                );
                let id = format!(
                    "{header}.{}.sim-signature",
                    b64(&serde_json::json!({
                        "exp": exp,
                        "https://api.openai.com/auth": { "chatgpt_plan_type": "plus" },
                    }))
                );
                (
                    access,
                    id,
                    format!("codex-rt-{family}-{generation}-{serial}"),
                )
            }
            Style::Grok => (
                format!("grok-at-{family}-{generation}-{serial}"),
                String::new(),
                format!("grok-rt-{family}-{generation}-{serial}"),
            ),
        };
        entry.current_refresh = refresh_token.clone();
        entry.access.insert(access_token.clone(), (generation, exp));
        self.issued.push(access_token.clone());
        self.issued.push(refresh_token.clone());
        if !id_token.is_empty() {
            self.issued.push(id_token.clone());
        }
        IssuedLogin {
            family,
            access_token,
            id_token,
            refresh_token,
            expires_in,
        }
    }

    /// Process a refresh grant: rotate, or detect reuse. Returns the status
    /// and body, and the outcome label.
    fn refresh(&mut self, style: Style, presented: &str) -> (u16, serde_json::Value, &'static str) {
        let family = self.families.iter().position(|family| {
            family.style == style
                && (family.current_refresh == presented || family.retired.contains(presented))
        });
        let Some(index) = family else {
            return (400, invalid_grant(), "unknown_token");
        };
        let entry = &mut self.families[index];
        if entry.revoked {
            return (400, invalid_grant(), "family_revoked");
        }
        if entry.current_refresh != presented {
            // Reuse: the whole family is revoked.
            entry.revoked = true;
            return match style {
                Style::Codex => (
                    401,
                    serde_json::json!({ "error": {
                        "code": "refresh_token_reused",
                        "message": "Your refresh token has already been used to generate a new access token.",
                    }}),
                    "reuse",
                ),
                Style::Grok => (400, invalid_grant(), "reuse"),
            };
        }
        entry.retired.insert(presented.to_string());
        let issued = self.issue(index);
        (200, issued.token_answer(style), "rotated")
    }
}

fn invalid_grant() -> serde_json::Value {
    serde_json::json!({ "error": "invalid_grant", "error_description": "refresh token is not valid" })
}

impl RotatingProviderSim {
    /// Start the simulator; access tokens become due for refresh after
    /// `lifetime`.
    pub async fn start(dir: &Path, lifetime: Duration) -> Self {
        let ca = generate_ca("agent-harbor-test-rotating-provider-ca").expect("provider CA");
        let leaf = issue_server_certificate(&ca.cert_pem, &ca.key_pem, &["localhost".to_string()])
            .expect("provider leaf");
        let ca_path = dir.join("rotating-provider-ca.pem");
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

    /// The `--route` arguments sending the Codex and Grok hosts (inference
    /// and token endpoints) here.
    pub fn route_args(&self) -> Vec<String> {
        ["chatgpt.com", "api.x.ai", "auth.openai.com", "auth.x.ai"]
            .iter()
            .map(|host| format!("{host}=https://localhost:{}", self.addr.port()))
            .collect()
    }

    /// A new login family of `style` (what `codex login` / `grok login` on
    /// the proxy host would have stored).
    pub fn new_login(&self, style: Style) -> IssuedLogin {
        let mut state = State::lock(&self.state);
        state.families.push(Family {
            style,
            current_refresh: String::new(),
            retired: HashSet::new(),
            revoked: false,
            access: HashMap::new(),
            generation: 0,
        });
        let index = state.families.len() - 1;
        state.issue(index)
    }

    /// Refresh `family` directly, as a copy the proxy does not know about
    /// (or a lost request) would; the new pair.
    pub fn refresh_directly(&self, family: usize) -> IssuedLogin {
        let mut state = State::lock(&self.state);
        let current = state.families[family].current_refresh.clone();
        state.families[family].retired.insert(current);
        state.issue(family)
    }

    /// Change how long new access tokens live before they are due.
    pub fn set_lifetime(&self, lifetime: Duration) {
        State::lock(&self.state).lifetime_secs =
            i64::try_from(lifetime.as_secs()).expect("lifetime");
    }

    /// Inject `failure` into the next refresh grant of `style`.
    pub fn inject(&self, style: Style, failure: Inject) {
        State::lock(&self.state).inject.entry(style).or_default().push_back(failure);
    }

    /// Answer the next inference request of `style` with `401`.
    pub fn force_401(&self, style: Style) {
        *State::lock(&self.state).force_401.entry(style).or_default() += 1;
    }

    /// Every refresh grant received so far.
    pub fn grants(&self) -> Vec<GrantRecord> {
        State::lock(&self.state).grants.clone()
    }

    /// Every inference request received so far.
    pub fn inferences(&self) -> Vec<InferenceRecord> {
        State::lock(&self.state).inferences.clone()
    }

    /// Every token issued so far.
    pub fn issued_tokens(&self) -> Vec<String> {
        State::lock(&self.state).issued.clone()
    }

    /// Whether `family` was revoked by reuse detection.
    pub fn revoked(&self, family: usize) -> bool {
        State::lock(&self.state).families[family].revoked
    }

    /// The current refresh token of `family`.
    pub fn current_refresh(&self, family: usize) -> String {
        State::lock(&self.state).families[family].current_refresh.clone()
    }

    /// How many grants are hanging (or withheld by [`Inject::HoldAnswer`]).
    pub fn hung(&self) -> usize {
        State::lock(&self.state).hung
    }

    /// Send the answers withheld by [`Inject::HoldAnswer`].
    pub fn release_answers(&self) {
        State::lock(&self.state).answers_released = true;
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
        let (status, answer) = match (method.as_str(), path.as_str()) {
            ("GET", "/.well-known/openid-configuration") => (
                200,
                serde_json::json!({
                    "issuer": "https://auth.x.ai",
                    "token_endpoint": "https://auth.x.ai/oauth2/token",
                    "jwks_uri": "https://auth.x.ai/.well-known/jwks.json",
                }),
            ),
            ("POST", "/oauth/token") => {
                let grant: serde_json::Value =
                    serde_json::from_slice(&body).unwrap_or(serde_json::Value::Null);
                if grant["client_id"] != CODEX_CLIENT_ID || grant["grant_type"] != "refresh_token" {
                    (400, serde_json::json!({ "error": "invalid_request" }))
                } else {
                    let presented = grant["refresh_token"].as_str().unwrap_or("").to_string();
                    match Self::grant(state, Style::Codex, &presented).await {
                        Some(answer) => answer,
                        None => return,
                    }
                }
            }
            ("POST", "/oauth2/token") => {
                let form: HashMap<String, String> = url_form(&body);
                if form.get("client_id").map(String::as_str) != Some(GROK_CLIENT_ID)
                    || form.get("grant_type").map(String::as_str) != Some("refresh_token")
                {
                    (400, serde_json::json!({ "error": "invalid_request" }))
                } else {
                    let presented = form.get("refresh_token").cloned().unwrap_or_default();
                    match Self::grant(state, Style::Grok, &presented).await {
                        Some(answer) => answer,
                        None => return,
                    }
                }
            }
            _ => Self::inference(state, &observed, &path),
        };
        let body = answer.to_string();
        let response = format!(
            "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
            body.len()
        );
        let _ = stream.write_all(response.as_bytes()).await;
        let _ = stream.shutdown().await;
    }

    /// Process one refresh grant (with any injected failure); `None` for a
    /// hang (the caller writes nothing).
    async fn grant(
        state: &Arc<Mutex<State>>,
        style: Style,
        presented: &str,
    ) -> Option<(u16, serde_json::Value)> {
        let (inject, family) = {
            let mut state = State::lock(state);
            let inject = state.inject.get_mut(&style).and_then(VecDeque::pop_front);
            let family = state.families.iter().position(|family| {
                family.current_refresh == presented || family.retired.contains(presented)
            });
            (inject, family)
        };
        let record = |outcome: &'static str| {
            State::lock(state).grants.push(GrantRecord {
                style,
                family,
                presented: presented.to_string(),
                outcome,
                at: std::time::Instant::now(),
            });
        };
        match inject {
            Some(Inject::InvalidGrant) => {
                record("injected_invalid_grant");
                Some((400, invalid_grant()))
            }
            Some(Inject::ServerError) => {
                record("injected_5xx");
                Some((500, serde_json::json!({ "error": "server_error" })))
            }
            Some(hang @ (Inject::HangBeforeProcessing | Inject::HangAfterProcessing)) => {
                {
                    let mut state = State::lock(state);
                    if hang == Inject::HangAfterProcessing {
                        let _ = state.refresh(style, presented);
                    }
                    state.hung += 1;
                }
                record(if hang == Inject::HangAfterProcessing {
                    "hang_after_processing"
                } else {
                    "hang_before_processing"
                });
                // The proxy is killed while it waits.
                sleep(Duration::from_secs(600)).await;
                None
            }
            Some(Inject::HoldAnswer) => {
                let (status, answer, outcome) = {
                    let mut state = State::lock(state);
                    let processed = state.refresh(style, presented);
                    state.hung += 1;
                    processed
                };
                record(outcome);
                while !State::lock(state).answers_released {
                    sleep(Duration::from_millis(20)).await;
                }
                Some((status, answer))
            }
            None => {
                let (status, answer, outcome) = State::lock(state).refresh(style, presented);
                record(outcome);
                Some((status, answer))
            }
        }
    }

    fn inference(
        state: &Arc<Mutex<State>>,
        request: &ObservedRequest,
        path: &str,
    ) -> (u16, serde_json::Value) {
        let style = if path.starts_with("/backend-api/") {
            Style::Codex
        } else {
            Style::Grok
        };
        let authorization = request.header_values("authorization").join(",");
        let token = authorization.strip_prefix("Bearer ").unwrap_or("").to_string();
        let mut state = State::lock(state);
        let now = chrono::Utc::now().timestamp();
        let mut generation = None;
        let mut valid = false;
        for family in state.families.iter().filter(|family| family.style == style) {
            if let Some((issued_generation, exp)) = family.access.get(&token) {
                generation = Some((*issued_generation, family.generation));
                valid = !family.revoked && *exp > now;
            }
        }
        let forced = state.force_401.get_mut(&style).filter(|count| **count > 0).map(|count| {
            *count -= 1;
        });
        let status = if valid && forced.is_none() { 200 } else { 401 };
        state.inferences.push(InferenceRecord {
            style,
            authorization,
            chatgpt_account_id: request.header_values("chatgpt-account-id").into_iter().next(),
            status,
            generation,
        });
        if status == 200 {
            (
                200,
                serde_json::json!({ "ok": true, "source": "rotating-provider" }),
            )
        } else {
            (
                401,
                serde_json::json!({ "error": { "code": "token_expired" } }),
            )
        }
    }
}

/// Decode an `application/x-www-form-urlencoded` body.
fn url_form(body: &[u8]) -> HashMap<String, String> {
    reqwest::Url::parse(&format!(
        "http://form.invalid/?{}",
        String::from_utf8_lossy(body)
    ))
    .map(|url| url.query_pairs().map(|(k, v)| (k.into_owned(), v.into_owned())).collect())
    .unwrap_or_default()
}
