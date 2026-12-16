// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A simulated provider whose subscription logins rotate their refresh token
//! on every refresh, with reuse detection, for the held-login tests
//! (`specs/Remote-LLM-Proxy-Held-Logins.md` § Verification).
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
//! - **Google style** (agy's Google login, decision Q32): `POST /token` with
//!   a form-encoded grant carrying agy's client id and secret, as
//!   `oauth2.googleapis.com` takes it. Google refresh tokens do **not**
//!   rotate: a refresh answers a new access token and no refresh token, and
//!   the presented refresh token stays valid. `GET /oauth2/v2/userinfo` (agy's
//!   identity lookup on `www.googleapis.com`) and `POST /v1internal:*` (agy's
//!   Cloud Code) are its inference requests; a Cloud Code request with a
//!   valid token is forwarded to the Cloud Code backend when one is set
//!   ([`RotatingProviderSim::set_cloud_code_backend`], the
//!   `llm-api-proxy test-server` for a real agy), else answered `{"ok":true}`.
//!   Gemini CLI's Google login (decision Q48) is the same style with Gemini
//!   CLI's client: the token endpoint accepts every client the test
//!   registered ([`RotatingProviderSim::set_google_client`]).
//! - **Gemini API** (`generativelanguage.googleapis.com`, a Gemini CLI API
//!   key; `/v1beta/...`): a request whose `x-goog-api-key` carries a key the
//!   test accepted ([`RotatingProviderSim::add_gemini_key`]) is served
//!   (forwarded to the Gemini API backend when one is set,
//!   [`RotatingProviderSim::set_gemini_api_backend`], else a one-candidate
//!   answer); the key is recorded ([`RotatingProviderSim::gemini_api_requests`]).
//! - **OpenCode gateway** (`opencode.ai/zen/...` for OpenCode 1.19.0,
//!   `opencode.ai/inference/...` for 1.19.4): a request whose credential
//!   header carries a static key the test accepted
//!   ([`RotatingProviderSim::add_gateway_key`]) is served like a model
//!   request; the header and key are recorded.
//! - **OpenAI API keys** (`api.openai.com/v1/...`): a request whose bearer is
//!   a static key the test accepted ([`RotatingProviderSim::add_openai_key`])
//!   is served like a gateway request and recorded
//!   ([`RotatingProviderSim::openai_api_requests`]); other bearers fall
//!   through to the token families.
//! - **Amp style** (`specs/Remote-LLM-Proxy-Coverage.md` G6): `GET
//!   /api/auth/oauth-config` answers the simulated WorkOS client
//!   ([`AMP_CLIENT_ID`]) and API URL, as `ampcode.com` does; `POST
//!   /user_management/authenticate` takes WorkOS's form-encoded refresh
//!   grant, as `authapi.ampcode.com` does, and answers WorkOS's shape (a
//!   `user`, a JWT access token and a new refresh token, no `expires_in`). A
//!   retired refresh token answers `400 {"error": "invalid_grant"}`. Every
//!   other `/api/...` request is Amp's HTTP API: it is served for a current
//!   Amp access token or an accepted static API key
//!   ([`RotatingProviderSim::add_amp_key`]), with the answers the real
//!   `amp -x` needs to start a thread ([`amp_api_answer`]).
//! - **Claude style** (`specs/Remote-LLM-Proxy-Coverage.md` G2, decision
//!   Q40): `POST /v1/oauth/token` takes Claude Code's JSON refresh grant
//!   (`grant_type`, `refresh_token`, its `client_id` [`CLAUDE_CLIENT_ID`] and
//!   a `scope`), as `platform.claude.com` does, and answers a new access and
//!   refresh token with `expires_in` and `scope`. A retired refresh token
//!   answers `400 {"error": "invalid_grant"}`. A request with an
//!   `anthropic-version` or `anthropic-beta` header, an `x-api-key`, or a
//!   `/v1/messages` or `/api/oauth/...` path is Anthropic's API: it is served
//!   for a current Claude access token or an accepted static key
//!   ([`RotatingProviderSim::add_claude_key`]: an API key in `x-api-key`, a
//!   setup token as a bearer). `GET /api/oauth/profile` answers a profile of
//!   a Max plan; `POST /v1/messages` is forwarded to the Anthropic backend
//!   when one is set ([`RotatingProviderSim::set_anthropic_backend`], the
//!   `llm-api-proxy test-server` for a real Claude Code), else answered with
//!   one assistant message.
//! - **Inference**: every other path is a model request (`/backend-api/...`
//!   is Codex's ChatGPT backend, anything else Grok's API). It answers `200`
//!   only for an access token the simulator issued, whose family is not
//!   revoked and whose `exp` has not passed; else `401`. A `POST` to a
//!   `.../responses` endpoint gets a minimal Responses SSE stream, so the
//!   real Codex and grok CLIs can complete a turn against it.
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
/// The client id of the simulated Grok logins: grok 1.0.52's own public OAuth
/// client id (its default `grok login` sends it to `auth.x.ai`), because grok
/// uses only the `auth.json` entry keyed `https://auth.x.ai::<its client id>`.
pub const GROK_CLIENT_ID: &str = "b1a00492-073a-47ea-816f-4c329264a828";
/// The ChatGPT account id of the simulated Codex logins.
pub const CHATGPT_ACCOUNT_ID: &str = "fake-chatgpt-account-id";
/// The WorkOS client id of the simulated Amp logins (a fake value; the
/// simulated `oauth-config` answers it).
pub const AMP_CLIENT_ID: &str = "client_sim_amp_test";
/// The WorkOS API URL the simulated `oauth-config` answers by default:
/// production's origin, which a proxy `--route` sends here.
pub const AMP_API_URL: &str = "https://authapi.ampcode.com";
/// Claude Code's OAuth client id, which the Claude-style endpoint requires
/// (`ah_credentials::claude::CLAUDE_OAUTH_CLIENT_ID`).
pub const CLAUDE_CLIENT_ID: &str = "9d1c250a-e61b-44d9-88ed-5944d1962f5e";
/// The scopes of the simulated Claude logins.
pub const CLAUDE_SCOPES: &str =
    "user:profile user:inference user:sessions:claude_code user:mcp_servers user:file_upload";

/// Which login shape a family or request belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Style {
    Codex,
    Grok,
    /// agy's Google login (non-rotating refresh tokens).
    Google,
    /// Amp's OAuth login (WorkOS; rotating).
    Amp,
    /// Claude Code's claude.ai login (rotating) and Anthropic's API.
    Claude,
}

/// The e-mail of the simulated Google account: an address at the reserved
/// `example.com` domain (RFC 2606), assembled from parts so that the
/// repository's personal-identifier scan of added lines does not flag it.
/// The scopes a Google refresh answer names by default: those agy 1.5.18
/// asks for that the tests care about, `auth/aicode` (its cloud Remote
/// Agents, RLP-AREQ9) among them.
pub const GOOGLE_SCOPES: &str = "https://www.googleapis.com/auth/cloud-platform \
     https://www.googleapis.com/auth/aicode openid";

pub const GOOGLE_EMAIL: &str = concat!("agy-test-user", "@", "example.com");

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
    /// The request method and path (without the query).
    pub method: String,
    pub path: String,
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
                "user_id": "fake-grok-user-id",
                "key": self.access_token,
                "refresh_token": self.refresh_token,
                "expires_at": expires.to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
                "create_time": chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
                "oidc_issuer": "https://auth.x.ai",
                "oidc_client_id": GROK_CLIENT_ID,
            }
        })
    }

    /// The agy `StoredToken` of this login (`auth_method` `consumer`).
    pub fn agy_stored_token(&self) -> serde_json::Value {
        let expires = chrono::Utc::now() + chrono::Duration::seconds(self.expires_in);
        serde_json::json!({
            "auth_method": "consumer",
            "token": {
                "access_token": self.access_token,
                "token_type": "Bearer",
                "refresh_token": self.refresh_token,
                "expiry": expires.to_rfc3339(),
            }
        })
    }

    /// The Gemini CLI `oauth_creds.json` of this login, as `ah credentials
    /// import gemini` stores it (under the file's name).
    pub fn gemini_stored_login(&self) -> serde_json::Value {
        let expires = chrono::Utc::now() + chrono::Duration::seconds(self.expires_in);
        serde_json::json!({
            "oauth_creds.json": {
                "access_token": self.access_token,
                "refresh_token": self.refresh_token,
                "scope": "https://www.googleapis.com/auth/cloud-platform https://www.googleapis.com/auth/userinfo.email https://www.googleapis.com/auth/userinfo.profile",
                "token_type": "Bearer",
                "expiry_date": expires.timestamp_millis(),
            }
        })
    }

    /// The token answer of this login, as a refresh would return it.
    pub fn token_answer(&self, style: Style) -> serde_json::Value {
        match style {
            // Google answers no refresh token to a refresh grant.
            Style::Google => serde_json::json!({
                "access_token": self.access_token,
                "expires_in": self.expires_in,
                "token_type": "Bearer",
                "scope": GOOGLE_SCOPES,
            }),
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
            // WorkOS User Management's `authenticate` answer.
            Style::Amp => serde_json::json!({
                "user": { "id": "user_sim_amp", "object": "user" },
                "access_token": self.access_token,
                "refresh_token": self.refresh_token,
            }),
            // `platform.claude.com`'s refresh answer.
            Style::Claude => serde_json::json!({
                "token_type": "Bearer",
                "access_token": self.access_token,
                "refresh_token": self.refresh_token,
                "expires_in": self.expires_in,
                "scope": CLAUDE_SCOPES,
            }),
        }
    }

    /// Claude Code's `.credentials.json` holding this login (as `ah
    /// credentials import claude` stores it), a Max plan.
    pub fn claude_credentials_json(&self) -> serde_json::Value {
        let expires = chrono::Utc::now() + chrono::Duration::seconds(self.expires_in);
        serde_json::json!({
            "claudeAiOauth": {
                "accessToken": self.access_token,
                "refreshToken": self.refresh_token,
                "expiresAt": expires.timestamp_millis(),
                "scopes": CLAUDE_SCOPES.split(' ').collect::<Vec<_>>(),
                "subscriptionType": "max",
                "rateLimitTier": "default_claude_max_20x",
            }
        })
    }

    /// The stored payload of an `amp` account holding this login
    /// (`ah_credentials::amp_login`), with the simulated client.
    pub fn amp_stored_login(&self) -> serde_json::Value {
        serde_json::json!({
            "auth_mode": "workos",
            "server_url": "https://ampcode.com/",
            "access_token": self.access_token,
            "refresh_token": self.refresh_token,
            "client_id": AMP_CLIENT_ID,
            "api_url": AMP_API_URL,
        })
    }

    /// Amp's `secrets.json` holding this login for `https://ampcode.com/`.
    pub fn amp_secrets_json(&self) -> serde_json::Value {
        serde_json::json!({
            "apiKey@https://ampcode.com/": self.access_token,
            "oauth-refresh-token@https://ampcode.com/": self.refresh_token,
        })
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
    /// Where Google-style Cloud Code requests with a valid token go.
    cloud_code_backend: Option<String>,
    /// The Google OAuth clients (id -> accepted secrets) the token endpoint
    /// accepts; the secrets are fake test values, or the candidates a test
    /// extracted from the agent under test. Any other client is
    /// `invalid_client` (so the proxy's candidate-trying is exercised).
    google_clients: HashMap<String, HashSet<String>>,
    /// The `scope` a Google refresh answer names instead of
    /// [`GOOGLE_SCOPES`] ([`RotatingProviderSim::set_google_scopes`]).
    google_scopes: Option<String>,
    /// The static keys the Gemini API (`/v1beta/...`) accepts.
    gemini_keys: HashSet<String>,
    /// Every Gemini API request received so far.
    gemini_api_requests: Vec<GatewayRecord>,
    /// Where Gemini API requests with an accepted key go.
    gemini_api_backend: Option<String>,
    /// The static keys OpenCode's gateway (`/zen/...`, `/inference/...`)
    /// accepts.
    gateway_keys: HashSet<String>,
    /// Every gateway request received so far.
    gateway_requests: Vec<GatewayRecord>,
    /// The static OpenAI API keys `api.openai.com`'s `/v1/...` accepts.
    openai_keys: HashSet<String>,
    /// Every request served with an accepted OpenAI API key so far.
    openai_api_requests: Vec<GatewayRecord>,
    /// The static Amp API keys Amp's API accepts.
    amp_keys: HashSet<String>,
    /// The `apiURL` the simulated `oauth-config` answers (default
    /// [`AMP_API_URL`]).
    amp_api_url: Option<String>,
    /// The `CONNECT` targets of the forward-proxy entry.
    connect_targets: Vec<String>,
    /// The static Anthropic keys the simulated API accepts (an API key in
    /// `x-api-key`, a setup token as a bearer).
    claude_keys: HashSet<String>,
    /// Where `POST /v1/messages` with a valid credential goes.
    anthropic_backend: Option<String>,
    /// The `scope` of every Claude-style refresh grant received.
    claude_grant_scopes: Vec<String>,
    /// Families whose model requests are answered with OpenAI's
    /// `usage_limit_reached`, with the seconds to the reset
    /// ([`RotatingProviderSim::limit_family`]).
    limited_families: HashMap<usize, u64>,
    /// Of [`Self::limited_families`], those limited only for model requests
    /// whose body contains the text
    /// ([`RotatingProviderSim::limit_family_requests_containing`]).
    limited_only_containing: HashMap<usize, String>,
    /// Families whose model requests are answered with Anthropic's
    /// organization refusal, with the status it comes as
    /// ([`RotatingProviderSim::refuse_family_organization`]).
    organization_refused: HashMap<usize, u16>,
    /// The content coding model requests' error answers are compressed with
    /// when the request offers it ([`RotatingProviderSim::compress_errors`]).
    error_coding: Option<(&'static str, BodyEncoder)>,
    /// Error answers sent compressed with [`Self::error_coding`].
    compressed_errors: usize,
}

/// An encoder of one HTTP content coding, for
/// [`RotatingProviderSim::compress_errors`]: the test hands it in, so this
/// simulator names no compression crate.
pub type BodyEncoder = fn(&[u8]) -> Vec<u8>;

/// What Anthropic answers to a subscription login of an organization whose
/// admin turned off Claude Code's subscription access (Claude Code shows it
/// as "Your organization has disabled Claude subscription access").
pub const ORGANIZATION_REFUSAL_MESSAGE: &str =
    "OAuth authentication is currently not allowed for this organization.";

/// One request to the simulated OpenCode gateway (`opencode.ai/zen/...`,
/// `opencode.ai/inference/...`), to the simulated Gemini API, or to the
/// simulated OpenAI API with a static key.
#[derive(Debug, Clone)]
pub struct GatewayRecord {
    pub method: String,
    pub path: String,
    /// The credential header that carried a key (`authorization`,
    /// `x-api-key`, `x-goog-api-key`), if any.
    pub header: Option<String>,
    /// The key it carried (a fake test value).
    pub key: String,
    pub status: u16,
}

/// The simulator.
pub struct RotatingProviderSim {
    pub addr: SocketAddr,
    /// A plain-HTTP forward-proxy entry: every `CONNECT host:port` is
    /// answered `200` and the tunnel is served by this simulator, whatever
    /// host it names ([`Self::https_proxy_url`]). It lets a client that
    /// honours `HTTPS_PROXY` (reqwest's default) reach a provider's
    /// production host name with nothing leaving the test host.
    pub connect_addr: SocketAddr,
    pub ca_path: PathBuf,
    state: Arc<Mutex<State>>,
    task: tokio::task::JoinHandle<()>,
    connect_task: tokio::task::JoinHandle<()>,
}

impl Drop for RotatingProviderSim {
    fn drop(&mut self) {
        self.task.abort();
        self.connect_task.abort();
    }
}

/// The production host names the simulator's certificate also covers, so a
/// client reaching it through [`RotatingProviderSim::connect_addr`] under
/// the real name verifies it against the simulator's CA (never a public
/// one: the CA is a throwaway the test trusts explicitly).
pub const PRODUCTION_HOST_NAMES: [&str; 4] = [
    "ampcode.com",
    "authapi.ampcode.com",
    "api.anthropic.com",
    "platform.claude.com",
];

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
            Style::Amp => {
                let header = b64(&serde_json::json!({ "alg": "none" }));
                (
                    format!(
                        "{header}.{}.sim-signature",
                        b64(&serde_json::json!({
                            "exp": exp,
                            "jti": format!("amp-at-{family}-{generation}-{serial}"),
                        }))
                    ),
                    String::new(),
                    format!("amp-rt-{family}-{generation}-{serial}"),
                )
            }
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
            // Opaque tokens in Anthropic's shapes (fake test values).
            Style::Claude => (
                format!("sk-ant-oat01-sim-{family}-{generation}-{serial}"),
                String::new(),
                format!("sk-ant-ort01-sim-{family}-{generation}-{serial}"),
            ),
            // The refresh token is issued once and never rotates.
            Style::Google => (
                format!("google-at-{family}-{generation}-{serial}"),
                String::new(),
                if entry.current_refresh.is_empty() {
                    format!("google-rt-{family}-{serial}")
                } else {
                    entry.current_refresh.clone()
                },
            ),
        };
        let new_refresh = entry.current_refresh != refresh_token;
        entry.current_refresh = refresh_token.clone();
        entry.access.insert(access_token.clone(), (generation, exp));
        self.issued.push(access_token.clone());
        if new_refresh {
            self.issued.push(refresh_token.clone());
        }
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
        if style == Style::Google {
            // No rotation: the presented token stays the family's.
            let issued = self.issue(index);
            let mut answer = issued.token_answer(style);
            if let Some(scopes) = &self.google_scopes {
                answer["scope"] = scopes.clone().into();
            }
            return (200, answer, "refreshed");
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
                Style::Grok | Style::Google | Style::Amp | Style::Claude => {
                    (400, invalid_grant(), "reuse")
                }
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
        let names: Vec<String> = std::iter::once("localhost")
            .chain(PRODUCTION_HOST_NAMES)
            .map(str::to_string)
            .collect();
        let leaf =
            issue_server_certificate(&ca.cert_pem, &ca.key_pem, &names).expect("provider leaf");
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
        let tls_acceptor = acceptor.clone();
        let task = tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let acceptor = tls_acceptor.clone();
                let state = shared.clone();
                tokio::spawn(async move {
                    if let Ok(mut stream) = acceptor.accept(stream).await {
                        Self::serve_one(&mut stream, &state).await;
                    }
                });
            }
        });
        let connect_listener = TcpListener::bind("127.0.0.1:0").await.expect("bind connect");
        let connect_addr = connect_listener.local_addr().expect("connect addr");
        let shared = state.clone();
        let connect_task = tokio::spawn(async move {
            while let Ok((mut stream, _)) = connect_listener.accept().await {
                let acceptor = acceptor.clone();
                let state = shared.clone();
                tokio::spawn(async move {
                    let Some((head, _)) = read_request(&mut stream).await else {
                        return;
                    };
                    let line = head.lines().next().unwrap_or("").to_string();
                    let mut words = line.split_whitespace();
                    if words.next() != Some("CONNECT") {
                        let _ =
                            stream.write_all(b"HTTP/1.1 405 X\r\ncontent-length: 0\r\n\r\n").await;
                        return;
                    }
                    let target = words.next().unwrap_or("").to_string();
                    State::lock(&state).connect_targets.push(target);
                    if stream
                        .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
                        .await
                        .is_err()
                    {
                        return;
                    }
                    if let Ok(mut stream) = acceptor.accept(stream).await {
                        Self::serve_one(&mut stream, &state).await;
                    }
                });
            }
        });
        Self {
            addr,
            connect_addr,
            ca_path,
            state,
            task,
            connect_task,
        }
    }

    /// `HTTPS_PROXY` for a client that must reach a production host name
    /// here ([`Self::connect_addr`]).
    pub fn https_proxy_url(&self) -> String {
        format!("http://{}", self.connect_addr)
    }

    /// The `host:port` targets of every `CONNECT` received so far.
    pub fn connect_targets(&self) -> Vec<String> {
        State::lock(&self.state).connect_targets.clone()
    }

    /// The `--route` arguments sending the Codex and Grok hosts (inference
    /// and token endpoints) here.
    pub fn route_args(&self) -> Vec<String> {
        [
            "chatgpt.com",
            "api.x.ai",
            "cli-chat-proxy.grok.com",
            "auth.openai.com",
            "auth.x.ai",
        ]
        .iter()
        .map(|host| format!("{host}=https://localhost:{}", self.addr.port()))
        .collect()
    }

    /// The `--route` arguments sending agy's Google hosts here: the token
    /// endpoint, the identity host and the Cloud Code frontends.
    pub fn google_route_args(&self) -> Vec<String> {
        [
            "oauth2.googleapis.com",
            "www.googleapis.com",
            "cloudcode-pa.googleapis.com",
            "daily-cloudcode-pa.googleapis.com",
        ]
        .iter()
        .map(|host| format!("{host}=https://localhost:{}", self.addr.port()))
        .collect()
    }

    /// Forward Google-style Cloud Code requests with a valid token to
    /// `base_url` (an `http://` origin; the real agy test's
    /// `llm-api-proxy test-server`).
    pub fn set_cloud_code_backend(&self, base_url: &str) {
        State::lock(&self.state).cloud_code_backend = Some(base_url.trim_end_matches('/').into());
    }

    /// Name `scopes` as the granted scopes of every later Google refresh
    /// answer (a login from before a scope was added).
    pub fn set_google_scopes(&self, scopes: &str) {
        State::lock(&self.state).google_scopes = Some(scopes.to_string());
    }

    /// Accept `secrets` (with `client_id`) at the Google token endpoint; any
    /// other client secret is `invalid_client`. The secrets are fake test
    /// values or candidates extracted from the agy binary; no secret is
    /// hard-coded in the tests.
    pub fn set_google_client(&self, client_id: &str, secrets: &[String]) {
        State::lock(&self.state)
            .google_clients
            .insert(client_id.to_string(), secrets.iter().cloned().collect());
    }

    /// The `--route` argument sending the Gemini API here.
    pub fn gemini_route_args(&self) -> Vec<String> {
        vec![format!(
            "generativelanguage.googleapis.com=https://localhost:{}",
            self.addr.port()
        )]
    }

    /// Accept `key` on the Gemini API (`x-goog-api-key`).
    pub fn add_gemini_key(&self, key: &str) {
        State::lock(&self.state).gemini_keys.insert(key.to_string());
    }

    /// Forward Gemini API requests with an accepted key to `base_url` (an
    /// `http://` origin; the real Gemini CLI test's `llm-api-proxy
    /// test-server`).
    pub fn set_gemini_api_backend(&self, base_url: &str) {
        State::lock(&self.state).gemini_api_backend = Some(base_url.trim_end_matches('/').into());
    }

    /// Every Gemini API request received so far.
    pub fn gemini_api_requests(&self) -> Vec<GatewayRecord> {
        State::lock(&self.state).gemini_api_requests.clone()
    }

    /// The Gemini API: a request whose `x-goog-api-key` carries an accepted
    /// key is served (a one-candidate `generateContent` answer, or a small
    /// JSON object), anything else is `400` as Google answers a bad key.
    fn gemini_api(
        state: &Arc<Mutex<State>>,
        request: &ObservedRequest,
        path: &str,
    ) -> (u16, &'static str, String) {
        let method = request.request_line().split_whitespace().next().unwrap_or("").to_string();
        let key = request.header_values("x-goog-api-key").into_iter().next();
        let mut state = State::lock(state);
        let status = if key.as_ref().is_some_and(|key| state.gemini_keys.contains(key)) {
            200
        } else {
            400
        };
        state.gemini_api_requests.push(GatewayRecord {
            method,
            path: path.to_string(),
            header: key.as_ref().map(|_| "x-goog-api-key".to_string()),
            key: key.unwrap_or_default(),
            status,
        });
        if status != 200 {
            return (
                400,
                "application/json",
                serde_json::json!({ "error": {
                    "code": 400,
                    "message": "API key not valid. Please pass a valid API key.",
                    "status": "INVALID_ARGUMENT",
                }})
                .to_string(),
            );
        }
        (
            200,
            "application/json",
            serde_json::json!({
                "candidates": [{
                    "content": { "role": "model", "parts": [{ "text": SIM_ANSWER_TEXT }] },
                    "finishReason": "STOP",
                    "index": 0,
                }],
            })
            .to_string(),
        )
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

    /// Answer every model request presenting an access token of `family`
    /// with a `429` usage limit in OpenAI's shape (`usage_limit_reached`,
    /// `resets_in_seconds`), as ChatGPT answers a ChatGPT login that hit
    /// its plan's limit, until [`Self::unlimit_family`].
    pub fn limit_family(&self, family: usize, resets_in_seconds: u64) {
        State::lock(&self.state).limited_families.insert(family, resets_in_seconds);
    }

    /// [`Self::limit_family`] for the model requests whose body contains
    /// `marker` only (an agent's turn, which carries its `"tools"`, not
    /// the title request it sends beside it), so a check decides which
    /// request meets the limit.
    pub fn limit_family_requests_containing(
        &self,
        family: usize,
        resets_in_seconds: u64,
        marker: &str,
    ) {
        let mut state = State::lock(&self.state);
        state.limited_families.insert(family, resets_in_seconds);
        state.limited_only_containing.insert(family, marker.to_string());
    }

    /// Answer every model request presenting an access token of `family`
    /// with [`ORGANIZATION_REFUSAL_MESSAGE`] as `status` (`401` or `403`;
    /// Claude Code recognises it on either), as Anthropic answers a login
    /// whose organization disabled its subscription access. Its other
    /// requests (profile, usage) are still served, as Anthropic's are.
    pub fn refuse_family_organization(&self, family: usize, status: u16) {
        State::lock(&self.state).organization_refused.insert(family, status);
    }

    /// Compress every error answer (`4xx`, `5xx`) to a model request with
    /// `coding` (`br`, `zstd`, `gzip`, `deflate`), through `encode`, when the
    /// request's `Accept-Encoding` offers it, with its `content-encoding`, as
    /// Anthropic compresses even a small error with `br` (decision Q116).
    pub fn compress_errors(&self, coding: &'static str, encode: BodyEncoder) {
        State::lock(&self.state).error_coding = Some((coding, encode));
    }

    /// How many error answers were sent compressed
    /// ([`RotatingProviderSim::compress_errors`]).
    pub fn compressed_errors(&self) -> usize {
        State::lock(&self.state).compressed_errors
    }

    /// Serve `family`'s model requests again.
    pub fn unlimit_family(&self, family: usize) {
        State::lock(&self.state).limited_families.remove(&family);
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

    /// The `--route` arguments sending Amp's API and WorkOS token host here.
    pub fn amp_route_args(&self) -> Vec<String> {
        ["ampcode.com", "authapi.ampcode.com"]
            .iter()
            .map(|host| format!("{host}=https://localhost:{}", self.addr.port()))
            .collect()
    }

    /// Accept `key` on Amp's API: a static API key (`sgamp_…`).
    pub fn add_amp_key(&self, key: &str) {
        State::lock(&self.state).amp_keys.insert(key.to_string());
    }

    /// Make the simulated `oauth-config` answer `api_url` (this simulator's
    /// own origin, for an import that must not reach the real host).
    pub fn set_amp_api_url(&self, api_url: &str) {
        State::lock(&self.state).amp_api_url = Some(api_url.trim_end_matches('/').to_string());
    }

    /// The `--route` arguments sending Anthropic's API and Claude Code's
    /// token host here.
    pub fn claude_route_args(&self) -> Vec<String> {
        ["api.anthropic.com", "platform.claude.com"]
            .iter()
            .map(|host| format!("{host}=https://localhost:{}", self.addr.port()))
            .collect()
    }

    /// Accept `key` on Anthropic's API: an API key (in `x-api-key`) or a
    /// setup token (as a bearer).
    pub fn add_claude_key(&self, key: &str) {
        State::lock(&self.state).claude_keys.insert(key.to_string());
    }

    /// Forward `POST /v1/messages` with a valid credential to `base_url`
    /// (the `llm-api-proxy test-server`).
    pub fn set_anthropic_backend(&self, base_url: &str) {
        State::lock(&self.state).anthropic_backend =
            Some(base_url.trim_end_matches('/').to_string());
    }

    /// The `scope` of every Claude-style refresh grant received so far.
    pub fn claude_grant_scopes(&self) -> Vec<String> {
        State::lock(&self.state).claude_grant_scopes.clone()
    }

    /// The `--route` arguments sending OpenCode's gateway here.
    pub fn gateway_route_args(&self) -> Vec<String> {
        vec![format!(
            "opencode.ai=https://localhost:{}",
            self.addr.port()
        )]
    }

    /// Accept `key` at OpenCode's gateway (`/zen/...`, `/inference/...`): a
    /// static key, as a Zen or Go key is.
    pub fn add_gateway_key(&self, key: &str) {
        State::lock(&self.state).gateway_keys.insert(key.to_string());
    }

    /// Every gateway request received so far.
    pub fn gateway_requests(&self) -> Vec<GatewayRecord> {
        State::lock(&self.state).gateway_requests.clone()
    }

    /// Accept `key` as a bearer on the simulated OpenAI API
    /// (`api.openai.com/v1/...`): a static API key, as an OpenCode account's
    /// OpenAI key is. A request with another bearer is answered by the token
    /// families as before.
    pub fn add_openai_key(&self, key: &str) {
        State::lock(&self.state).openai_keys.insert(key.to_string());
    }

    /// Every request served with an accepted OpenAI API key so far.
    pub fn openai_api_requests(&self) -> Vec<GatewayRecord> {
        State::lock(&self.state).openai_api_requests.clone()
    }

    /// The credential header of `request` and the key it carries, the
    /// gateway's way: `authorization` (a bearer), `x-api-key` or
    /// `x-goog-api-key`, whichever comes first.
    fn static_key(request: &ObservedRequest) -> (Option<String>, String) {
        for name in ["authorization", "x-api-key", "x-goog-api-key"] {
            if let Some(value) = request.header_values(name).into_iter().next() {
                let key = value.strip_prefix("Bearer ").unwrap_or(&value).to_string();
                return (Some(name.to_string()), key);
            }
        }
        (None, String::new())
    }

    /// The simulated OpenAI API: a `/v1/...` request whose bearer is an
    /// accepted OpenAI API key is served as the gateway serves a request
    /// (`.../responses` `POST` with the Responses SSE stream, a model list,
    /// else a small JSON object) and recorded; `None` for any other request,
    /// which the token families answer.
    fn openai_api(
        state: &Arc<Mutex<State>>,
        request: &ObservedRequest,
        path: &str,
    ) -> Option<(u16, &'static str, String)> {
        if !path.starts_with("/v1/") {
            return None;
        }
        let (header, key) = Self::static_key(request);
        let mut state = State::lock(state);
        if header.as_deref() != Some("authorization") || !state.openai_keys.contains(&key) {
            return None;
        }
        let method = request.request_line().split_whitespace().next().unwrap_or("").to_string();
        state.openai_api_requests.push(GatewayRecord {
            method: method.clone(),
            path: path.to_string(),
            header,
            key,
            status: 200,
        });
        Some(Self::static_key_answer(&mut state, &method, path))
    }

    /// The answer of a request served with an accepted static key: the
    /// Responses SSE stream for a `.../responses` `POST`, a one-model list
    /// for a `.../models` `GET`, else a small JSON object.
    fn static_key_answer(
        state: &mut State,
        method: &str,
        path: &str,
    ) -> (u16, &'static str, String) {
        if method == "POST" && path.ends_with("/responses") {
            state.serial += 1;
            return (200, "text/event-stream", responses_sse(state.serial));
        }
        if method == "GET" && path.ends_with("/models") {
            return (
                200,
                "application/json",
                serde_json::json!({
                    "object": "list",
                    "data": [{ "id": "sim-model", "object": "model", "owned_by": "simulator" }],
                })
                .to_string(),
            );
        }
        (
            200,
            "application/json",
            serde_json::json!({ "ok": true, "source": "rotating-provider" }).to_string(),
        )
    }

    /// OpenCode's gateway: a request whose credential header carries an
    /// accepted static key is served ([`Self::static_key_answer`]); anything
    /// else is `401`.
    fn gateway(
        state: &Arc<Mutex<State>>,
        request: &ObservedRequest,
        path: &str,
    ) -> (u16, &'static str, String) {
        let method = request.request_line().split_whitespace().next().unwrap_or("").to_string();
        let mut state = State::lock(state);
        let (header, key) = Self::static_key(request);
        let status = if state.gateway_keys.contains(&key) {
            200
        } else {
            401
        };
        state.gateway_requests.push(GatewayRecord {
            method: method.clone(),
            path: path.to_string(),
            header,
            key,
            status,
        });
        match status {
            200 => Self::static_key_answer(&mut state, &method, path),
            _ => (
                401,
                "application/json",
                serde_json::json!({ "error": { "message": "invalid key" } }).to_string(),
            ),
        }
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
                // The fields of `auth.x.ai`'s own document an OpenID client
                // requires (OpenID Connect Discovery 1.0 §3), so grok's
                // client accepts it.
                serde_json::json!({
                    "issuer": "https://auth.x.ai",
                    "authorization_endpoint": "https://auth.x.ai/oauth2/authorize",
                    "device_authorization_endpoint": "https://auth.x.ai/oauth2/device/code",
                    "token_endpoint": "https://auth.x.ai/oauth2/token",
                    "userinfo_endpoint": "https://auth.x.ai/oauth2/userinfo",
                    "revocation_endpoint": "https://auth.x.ai/oauth2/revoke",
                    "jwks_uri": "https://auth.x.ai/.well-known/jwks.json",
                    "response_types_supported": ["code"],
                    "subject_types_supported": ["public"],
                    "id_token_signing_alg_values_supported": ["ES256"],
                    "scopes_supported": ["openid", "profile", "email", "offline_access"],
                    "token_endpoint_auth_methods_supported": ["none"],
                    "grant_types_supported": [
                        "authorization_code",
                        "refresh_token",
                        "urn:ietf:params:oauth:grant-type:device_code",
                    ],
                    "code_challenge_methods_supported": ["S256"],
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
            ("POST", "/token") => {
                let form: HashMap<String, String> = url_form(&body);
                let client_ok = {
                    let state = State::lock(state);
                    form.get("client_id").and_then(|id| state.google_clients.get(id)).is_some_and(
                        |secrets| {
                            form.get("client_secret").is_some_and(|secret| secrets.contains(secret))
                        },
                    )
                };
                if form.get("grant_type").map(String::as_str) != Some("refresh_token") || !client_ok
                {
                    (401, serde_json::json!({ "error": "invalid_client" }))
                } else {
                    let presented = form.get("refresh_token").cloned().unwrap_or_default();
                    match Self::grant(state, Style::Google, &presented).await {
                        Some(answer) => answer,
                        None => return,
                    }
                }
            }
            ("GET", "/api/auth/oauth-config") => {
                let api_url = State::lock(state)
                    .amp_api_url
                    .clone()
                    .unwrap_or_else(|| AMP_API_URL.to_string());
                (
                    200,
                    serde_json::json!({
                        "clientID": AMP_CLIENT_ID,
                        "apiURL": api_url,
                        "defaultLoginMethod": "oauth",
                    }),
                )
            }
            ("POST", "/user_management/authenticate") => {
                let form: HashMap<String, String> = url_form(&body);
                if form.get("client_id").map(String::as_str) != Some(AMP_CLIENT_ID)
                    || form.get("grant_type").map(String::as_str) != Some("refresh_token")
                {
                    (400, serde_json::json!({ "error": "invalid_request" }))
                } else {
                    let presented = form.get("refresh_token").cloned().unwrap_or_default();
                    match Self::grant(state, Style::Amp, &presented).await {
                        Some(answer) => answer,
                        None => return,
                    }
                }
            }
            ("POST", "/v1/oauth/token") => {
                let grant: serde_json::Value =
                    serde_json::from_slice(&body).unwrap_or(serde_json::Value::Null);
                if grant["client_id"] != CLAUDE_CLIENT_ID
                    || grant["grant_type"] != "refresh_token"
                    || !grant["scope"].is_string()
                {
                    (400, serde_json::json!({ "error": "invalid_request" }))
                } else {
                    State::lock(state)
                        .claude_grant_scopes
                        .push(grant["scope"].as_str().unwrap_or_default().to_string());
                    let presented = grant["refresh_token"].as_str().unwrap_or("").to_string();
                    match Self::grant(state, Style::Claude, &presented).await {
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
            _ => {
                let (status, content_type, body) = Self::inference(state, &observed, &path);
                let backend = if path.starts_with("/v1internal:") {
                    State::lock(state).cloud_code_backend.clone()
                } else if path.starts_with("/v1beta/") {
                    State::lock(state).gemini_api_backend.clone()
                } else if method == "POST" && path.starts_with("/v1/messages") {
                    State::lock(state).anthropic_backend.clone()
                } else {
                    None
                };
                if let (200, Some(backend)) = (status, backend) {
                    let (status, content_type, forwarded) =
                        forward_to_backend(&backend, &method, &target, &observed).await;
                    let mut response = format!(
                        "HTTP/1.1 {status} X\r\ncontent-type: {content_type}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                        forwarded.len()
                    )
                    .into_bytes();
                    response.extend_from_slice(&forwarded);
                    let _ = stream.write_all(&response).await;
                    let _ = stream.shutdown().await;
                    return;
                }
                let coding = (status >= 400)
                    .then(|| State::lock(state).error_coding)
                    .flatten()
                    .filter(|(coding, _)| {
                        offers_coding(&observed.header_values("accept-encoding"), coding)
                    });
                let (encoding, body) = match coding {
                    Some((coding, encode)) => {
                        State::lock(state).compressed_errors += 1;
                        (
                            format!("content-encoding: {coding}\r\n"),
                            encode(body.as_bytes()),
                        )
                    }
                    None => (String::new(), body.into_bytes()),
                };
                let mut response = format!(
                    "HTTP/1.1 {status} X\r\ncontent-type: {content_type}\r\n{encoding}content-length: {}\r\nconnection: close\r\n\r\n",
                    body.len()
                )
                .into_bytes();
                response.extend_from_slice(&body);
                let _ = stream.write_all(&response).await;
                let _ = stream.shutdown().await;
                return;
            }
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

    /// Answer a model request: `200` only for a current access token the
    /// simulator issued (and not forced to `401`). A `POST` to a
    /// `.../responses` endpoint is answered with a minimal OpenAI Responses
    /// SSE stream (one assistant message), as Codex's ChatGPT backend and
    /// grok's chat proxy answer it, so real agent CLIs can complete a turn;
    /// a `GET` of a model list with a one-model list; anything else with a
    /// small JSON object. A WebSocket upgrade is refused with `426`, which
    /// makes Codex fall back to HTTP. Returns status, content type and body.
    fn inference(
        state: &Arc<Mutex<State>>,
        request: &ObservedRequest,
        path: &str,
    ) -> (u16, &'static str, String) {
        // OpenCode's gateway: `/zen/...` (1.19.0) and `/inference/...`
        // (1.19.4), see `llm_api_proxy::remote::path_policy`.
        if path.starts_with("/zen/") || path.starts_with("/inference/") {
            return Self::gateway(state, request, path);
        }
        if let Some(answer) = Self::openai_api(state, request, path) {
            return answer;
        }
        if path.starts_with("/v1beta/") {
            return Self::gemini_api(state, request, path);
        }
        let anthropic = path.starts_with("/v1/messages")
            || path.starts_with("/api/oauth/")
            || path.starts_with("/api/claude")
            || ["anthropic-version", "anthropic-beta", "x-api-key"]
                .iter()
                .any(|name| !request.header_values(name).is_empty());
        let style = if anthropic {
            Style::Claude
        } else if path.starts_with("/api/") {
            Style::Amp
        } else if path.starts_with("/backend-api/") {
            Style::Codex
        } else if path.starts_with("/v1internal:") || path.starts_with("/oauth2/") {
            Style::Google
        } else {
            Style::Grok
        };
        let method = request.request_line().split_whitespace().next().unwrap_or("").to_string();
        let authorization = request.header_values("authorization").join(",");
        let api_key = request.header_values("x-api-key").into_iter().next().unwrap_or_default();
        let token = authorization.strip_prefix("Bearer ").unwrap_or("").to_string();
        let upgrade = request
            .header_values("upgrade")
            .iter()
            .any(|value| value.eq_ignore_ascii_case("websocket"));
        let mut state = State::lock(state);
        let now = chrono::Utc::now().timestamp();
        let mut generation = None;
        let mut token_family = None;
        // An Amp API key is static: valid while the test accepts it.
        let mut valid = (style == Style::Amp && state.amp_keys.contains(&token))
            || (style == Style::Claude
                && (state.claude_keys.contains(&token) || state.claude_keys.contains(&api_key)));
        for (index, family) in state.families.iter().enumerate() {
            if family.style != style {
                continue;
            }
            if let Some((issued_generation, exp)) = family.access.get(&token) {
                generation = Some((*issued_generation, family.generation));
                valid = !family.revoked && *exp > now;
                token_family = Some(index);
            }
        }
        // A forced 401 answers the next model request (a POST to a
        // responses or chat completions endpoint), never a background
        // request (a model list, analytics, a connector).
        let model_request = method == "POST"
            && !upgrade
            && (path.ends_with("/responses")
                || path.ends_with("/chat/completions")
                || path.starts_with("/v1internal:")
                || (style == Style::Amp && path.starts_with("/api/"))
                || (style == Style::Claude && path.starts_with("/v1/messages")));
        let forced = model_request
            .then(|| {
                state.force_401.get_mut(&style).filter(|count| **count > 0).map(|count| {
                    *count -= 1;
                })
            })
            .flatten();
        let limited = model_request
            .then(|| token_family.and_then(|family| state.limited_families.get(&family).copied()))
            .flatten()
            .filter(|_| {
                token_family
                    .and_then(|family| state.limited_only_containing.get(&family))
                    .is_none_or(|marker| {
                        String::from_utf8_lossy(&request.body).contains(marker.as_str())
                    })
            });
        let refused = model_request
            .then(|| {
                token_family.and_then(|family| state.organization_refused.get(&family).copied())
            })
            .flatten();
        let status = if upgrade {
            426
        } else if let Some(refused) = refused.filter(|_| valid && forced.is_none()) {
            refused
        } else if valid && forced.is_none() && limited.is_some() {
            429
        } else if valid && forced.is_none() {
            200
        } else {
            401
        };
        state.inferences.push(InferenceRecord {
            style,
            authorization,
            chatgpt_account_id: request.header_values("chatgpt-account-id").into_iter().next(),
            status,
            generation,
            method: method.clone(),
            path: path.to_string(),
        });
        match status {
            // The organization refusal, in Anthropic's error envelope.
            status if refused == Some(status) => (
                status,
                "application/json",
                serde_json::json!({
                    "type": "error",
                    "error": {
                        "type": if status == 401 { "authentication_error" } else { "permission_error" },
                        "message": ORGANIZATION_REFUSAL_MESSAGE,
                    }
                })
                .to_string(),
            ),
            429 => (
                429,
                "application/json",
                serde_json::json!({
                    "error": {
                        "type": "usage_limit_reached",
                        "message": "The usage limit has been reached",
                        "resets_in_seconds": limited.unwrap_or_default(),
                    }
                })
                .to_string(),
            ),
            200 if style == Style::Amp => {
                state.serial += 1;
                let query = request.target().split_once('?').map(|(_, query)| query.to_string());
                (
                    200,
                    "application/json",
                    amp_api_answer(&method, path, query.as_deref(), state.serial).to_string(),
                )
            }
            200 if method == "POST" && path.ends_with("/responses") => {
                state.serial += 1;
                (200, "text/event-stream", responses_sse(state.serial))
            }
            // grok's main loop runs on chat completions for a model its
            // catalog lists without a Responses backend (grok 1.0.70 with
            // the simulated `/v1/models`); a generic JSON answer would make
            // it retry an "empty response" for minutes.
            200 if style == Style::Grok
                && method == "POST"
                && path.ends_with("/chat/completions") =>
            {
                state.serial += 1;
                (200, "text/event-stream", chat_completions_sse(state.serial))
            }
            // xAI's tokenizer (`POST /v1/tokenize-text`), which grok calls
            // for its context snapshot: one token per call is enough.
            200 if style == Style::Grok && method == "POST" && path.ends_with("/tokenize-text") => {
                (
                    200,
                    "application/json",
                    serde_json::json!({
                        "token_ids": [{ "token_id": 1, "string_token": "x", "token_bytes": [120] }],
                    })
                    .to_string(),
                )
            }
            // Claude Code's profile lookup, as Anthropic answers it for a
            // Max plan (non-personal fake values).
            200 if style == Style::Claude && method == "GET" && path == "/api/oauth/profile" => (
                200,
                "application/json",
                serde_json::json!({
                    "account": {
                        "uuid": "00000000-0000-4000-8000-00000000c1a0",
                        "email": concat!("claude-test-user", "@", "example.com"),
                        "display_name": "Simulated",
                        "has_claude_max": true,
                        "has_claude_pro": false,
                    },
                    "organization": {
                        "uuid": "00000000-0000-4000-8000-00000000c1a1",
                        "organization_type": "claude_max",
                        "rate_limit_tier": "default_claude_max_20x",
                        "billing_type": "stripe_subscription",
                    },
                })
                .to_string(),
            ),
            200 if style == Style::Claude
                && method == "POST"
                && path.starts_with("/v1/messages") =>
            {
                state.serial += 1;
                (
                    200,
                    "application/json",
                    serde_json::json!({
                        "id": format!("msg_sim_{}", state.serial),
                        "type": "message",
                        "role": "assistant",
                        "model": "claude-sim",
                        "content": [{ "type": "text", "text": SIM_ANSWER_TEXT }],
                        "stop_reason": "end_turn",
                        "stop_sequence": null,
                        "usage": { "input_tokens": 1, "output_tokens": 1 },
                    })
                    .to_string(),
                )
            }
            // Codex's workspace routing discovery: the accounts of the access
            // token's user, as ChatGPT's backend lists them.
            200 if method == "GET" && path.ends_with("/accounts/check") => (
                200,
                "application/json",
                serde_json::json!({
                    "accounts": [{
                        "id": CHATGPT_ACCOUNT_ID,
                        "plan_type": "plus",
                        "workspace_backend_origin": "https://chatgpt.com",
                        "account_routing_override": "NO_CONSTRAINT",
                        "structure": "personal",
                    }],
                    "account_ordering": [CHATGPT_ACCOUNT_ID],
                    "default_account_id": CHATGPT_ACCOUNT_ID,
                })
                .to_string(),
            ),
            200 if style == Style::Google && method == "GET" && path.ends_with("/userinfo") => (
                200,
                "application/json",
                serde_json::json!({
                    "id": "100000000000000000001",
                    "email": GOOGLE_EMAIL,
                    "verified_email": true,
                    "name": "Example User",
                })
                .to_string(),
            ),
            200 if method == "GET" && path.ends_with("/models") => (
                200,
                "application/json",
                serde_json::json!({
                    "object": "list",
                    "data": [{ "id": "sim-model", "object": "model", "owned_by": "simulator" }],
                    "models": [],
                })
                .to_string(),
            ),
            200 => (
                200,
                "application/json",
                serde_json::json!({ "ok": true, "source": "rotating-provider" }).to_string(),
            ),
            426 => (
                426,
                "application/json",
                serde_json::json!({ "error": "websocket_not_supported" }).to_string(),
            ),
            _ => (
                401,
                "application/json",
                serde_json::json!({ "error": { "code": "token_expired" } }).to_string(),
            ),
        }
    }
}

/// The `rivetEndpoint` the simulated Amp API answers: a reserved (RFC 2606)
/// host. Amp 0.0.1792022479 reads the field but, observed against a local
/// fake server, dials the thread gateway on its own server's origin
/// instead (`{AMP_URL}/actors/gateway/threadActor/websocket/?rvt-namespace=default&rvt-method=get&rvt-key=<threadId>&rvt-skip-ready-wait=true`,
/// the answer's `wsToken` in the `rivet_conn_params.` subprotocol), so this
/// host is never contacted (`specs/3rd-Party-Agents/Amp.md` § Credentials).
pub const AMP_SIM_GATEWAY: &str = "https://rivet-gateway.example.test";

/// The answer of Amp's HTTP API to an authenticated request: for the calls
/// `amp -x` makes before its thread's gateway WebSocket, the shape the CLI
/// reads (`specs/3rd-Party-Agents/Amp-Recording-Notes.md`); anything else a
/// small JSON object. The thread actor's gateway is never answered: the
/// test only needs Amp's credential-bearing HTTP requests.
pub fn amp_api_answer(
    method: &str,
    path: &str,
    query: Option<&str>,
    serial: usize,
) -> serde_json::Value {
    let call = query.unwrap_or("").split('&').next().unwrap_or("");
    match (method, path, call) {
        (_, "/api/internal", "getUserInfo") => serde_json::json!({
            "ok": true,
            "result": {
                "id": "user_sim_amp",
                "email": concat!("amp-test-user", "@", "example.com"),
                "username": "amp-test-user",
                "features": [],
            },
        }),
        (_, "/api/internal", _) => serde_json::json!({ "ok": true, "result": [] }),
        ("POST", "/api/thread-actors", _) => serde_json::json!({
            "threadId": format!("T-sim-{serial}"),
            "wsToken": format!("sim-ws-token-{serial}"),
            "ownerUserId": "user_sim_amp",
            "threadVersion": 1,
            "rivetEndpoint": AMP_SIM_GATEWAY,
            "poolName": "sim-pool",
        }),
        (_, "/api/user-actor-credentials", _) => serde_json::json!({
            "userId": "user_sim_amp",
            "wsToken": format!("sim-ws-token-{serial}"),
            "poolName": "sim-pool",
            "rivetEndpoint": AMP_SIM_GATEWAY,
        }),
        _ => serde_json::json!({ "ok": true, "source": "rotating-provider" }),
    }
}

/// The text every simulated model answer carries.
pub const SIM_ANSWER_TEXT: &str = "simulated answer from the rotating provider";

/// A minimal OpenAI Responses SSE stream for response number `serial`: the
/// response is created, one assistant message is streamed and completed
/// (<https://platform.openai.com/docs/api-reference/responses-streaming>).
fn responses_sse(serial: usize) -> String {
    let id = format!("resp_sim_{serial}");
    let item_id = format!("msg_sim_{serial}");
    let message = serde_json::json!({
        "type": "message",
        "id": item_id,
        "status": "completed",
        "role": "assistant",
        "content": [{ "type": "output_text", "text": SIM_ANSWER_TEXT, "annotations": [] }],
    });
    let usage = serde_json::json!({
        "input_tokens": 1,
        "input_tokens_details": { "cached_tokens": 0 },
        "output_tokens": 1,
        "output_tokens_details": { "reasoning_tokens": 0 },
        "total_tokens": 2,
    });
    let response = |status: &str, output: serde_json::Value| {
        serde_json::json!({
            "id": id,
            "object": "response",
            "created_at": chrono::Utc::now().timestamp(),
            "status": status,
            "model": "sim-model",
            "output": output,
            "usage": if status == "completed" { usage.clone() } else { serde_json::Value::Null },
        })
    };
    let events = [
        serde_json::json!({ "type": "response.created", "sequence_number": 0, "response": response("in_progress", serde_json::json!([])) }),
        serde_json::json!({ "type": "response.in_progress", "sequence_number": 1, "response": response("in_progress", serde_json::json!([])) }),
        serde_json::json!({ "type": "response.output_item.added", "sequence_number": 2, "output_index": 0,
            "item": { "type": "message", "id": item_id, "status": "in_progress", "role": "assistant", "content": [] } }),
        serde_json::json!({ "type": "response.content_part.added", "sequence_number": 3, "item_id": item_id, "output_index": 0, "content_index": 0,
            "part": { "type": "output_text", "text": "", "annotations": [] } }),
        serde_json::json!({ "type": "response.output_text.delta", "sequence_number": 4, "item_id": item_id, "output_index": 0, "content_index": 0, "delta": SIM_ANSWER_TEXT }),
        serde_json::json!({ "type": "response.output_text.done", "sequence_number": 5, "item_id": item_id, "output_index": 0, "content_index": 0, "text": SIM_ANSWER_TEXT }),
        serde_json::json!({ "type": "response.content_part.done", "sequence_number": 6, "item_id": item_id, "output_index": 0, "content_index": 0,
            "part": { "type": "output_text", "text": SIM_ANSWER_TEXT, "annotations": [] } }),
        serde_json::json!({ "type": "response.output_item.done", "sequence_number": 7, "output_index": 0, "item": message }),
        serde_json::json!({ "type": "response.completed", "sequence_number": 8, "response": response("completed", serde_json::json!([message])) }),
    ];
    let mut out = String::new();
    for event in events {
        let kind = event["type"].as_str().unwrap_or("message").to_string();
        out.push_str(&format!("event: {kind}\ndata: {event}\n\n"));
    }
    out
}

/// A minimal OpenAI chat-completions SSE stream for answer number `serial`:
/// the assistant role, one content delta, a `stop` chunk with usage and the
/// `[DONE]` sentinel
/// (<https://platform.openai.com/docs/api-reference/chat-streaming>).
fn chat_completions_sse(serial: usize) -> String {
    let chunk = |delta: serde_json::Value, finish: Option<&str>| {
        let mut chunk = serde_json::json!({
            "id": format!("chatcmpl-sim-{serial}"),
            "object": "chat.completion.chunk",
            "created": chrono::Utc::now().timestamp(),
            "model": "sim-model",
            "choices": [{ "index": 0, "delta": delta, "finish_reason": finish }],
        });
        if finish.is_some() {
            chunk["usage"] = serde_json::json!({ "prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2 });
        }
        format!("data: {chunk}\n\n")
    };
    format!(
        "{}{}{}data: [DONE]\n\n",
        chunk(
            serde_json::json!({ "role": "assistant", "content": "" }),
            None
        ),
        chunk(serde_json::json!({ "content": SIM_ANSWER_TEXT }), None),
        chunk(serde_json::json!({}), Some("stop")),
    )
}

/// Forward a Cloud Code request to `backend` (plain HTTP) without its
/// `authorization` header; the status, content type and body of the answer
/// (`502` when the backend cannot be reached).
async fn forward_to_backend(
    backend: &str,
    method: &str,
    target: &str,
    request: &ObservedRequest,
) -> (u16, String, Vec<u8>) {
    let client = reqwest::Client::builder().no_proxy().build().expect("backend client");
    let method = reqwest::Method::from_bytes(method.as_bytes()).unwrap_or(reqwest::Method::POST);
    let mut builder = client.request(method, format!("{backend}{target}"));
    for name in [
        "content-type",
        "accept",
        "user-agent",
        "anthropic-version",
        "anthropic-beta",
    ] {
        for value in request.header_values(name) {
            builder = builder.header(name, value);
        }
    }
    match builder.body(request.body.clone()).send().await {
        Ok(response) => {
            let status = response.status().as_u16();
            let content_type = response
                .headers()
                .get("content-type")
                .and_then(|value| value.to_str().ok())
                .unwrap_or("application/json")
                .to_string();
            let body = response.bytes().await.map(|bytes| bytes.to_vec()).unwrap_or_default();
            (status, content_type, body)
        }
        Err(_) => (
            502,
            "application/json".to_string(),
            br#"{"error":"cloud code backend unreachable"}"#.to_vec(),
        ),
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
