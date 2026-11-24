// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! How `ah history` and `ah mcp history` reach the daemon's history
//! endpoints (`/api/v1/history/*`).
//!
//! - **Inside a session** (`AH_SESSION_TOKEN` is set) the session's
//!   capability token is presented on the daemon's token-only session
//!   listener (`AH_DAEMON_SESSION_URL`), the only daemon port a sandbox can
//!   reach. The daemon then serves only the sources the token lists, masked,
//!   budgeted, audited and governed (`specs/Sensitive-Data-Sources.md`
//!   § "History conversation model and delivery as implemented (SDS8)").
//!   A session never falls back to another credential or to opening the
//!   store: without the listener the command fails.
//! - **Outside a session** a human's command uses a connection-bound GUI
//!   token minted over the control socket, like `ah audit data-sources`
//!   (`crate::data_access_cmd::DaemonUiClient`), so the daemon applies the
//!   human's budget, step-up and masking.
//!
//! No token is ever printed or logged.

use anyhow::{Context as _, Result, bail};
use serde_json::Value;
use zeroize::Zeroizing;

use crate::data_access_cmd::DaemonUiClient;
use ah_rest_server::data_auth::{SESSION_TOKEN_ENV, SESSION_URL_ENV};

/// A refusal or failure the daemon answered with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryCallError {
    /// The HTTP status.
    pub status: u16,
    /// The problem type's last segment (`data-source-not-granted`).
    pub problem: String,
    /// The problem's detail.
    pub detail: String,
}

impl std::fmt::Display for HistoryCallError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.problem.is_empty() {
            write!(f, "{}: {}", self.status, self.detail)
        } else {
            write!(f, "{} {}: {}", self.status, self.problem, self.detail)
        }
    }
}

impl std::error::Error for HistoryCallError {}

/// The credential a [`HistoryClient`] presents.
enum Credential {
    Session {
        base: String,
        token: Zeroizing<String>,
        http: reqwest::Client,
    },
    Ui(DaemonUiClient),
}

/// A client of the daemon's history endpoints.
pub struct HistoryClient {
    credential: Credential,
}

impl std::fmt::Debug for HistoryClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let kind = match self.credential {
            Credential::Session { .. } => "session",
            Credential::Ui(_) => "ui",
        };
        f.debug_struct("HistoryClient").field("credential", &kind).finish()
    }
}

/// The session token and listener of the environment, when this process
/// runs inside a session. A token without a listener is an error: a session
/// must not fall back to another way in.
pub fn session_credentials_from_env() -> Result<Option<(String, Zeroizing<String>)>> {
    session_credentials_from(
        ah_proc_contain::server_secrets::var(SESSION_TOKEN_ENV).ok(),
        std::env::var(SESSION_URL_ENV).ok(),
    )
}

/// [`session_credentials_from_env`] over explicit values.
pub fn session_credentials_from(
    token: Option<String>,
    url: Option<String>,
) -> Result<Option<(String, Zeroizing<String>)>> {
    let Some(token) = token.map(Zeroizing::new).filter(|token| !token.trim().is_empty()) else {
        return Ok(None);
    };
    let Some(url) = url.map(|url| url.trim().to_string()).filter(|url| !url.is_empty()) else {
        bail!(
            "this session holds a capability token ({SESSION_TOKEN_ENV}) but no daemon session \
             listener ({SESSION_URL_ENV}); a session reaches the daemon (its history, its \
             browser handoffs) only through that listener, so the session needs a network uplink \
             to it"
        );
    };
    let parsed =
        url::Url::parse(&url).with_context(|| format!("{SESSION_URL_ENV} is not a URL"))?;
    if parsed.scheme() != "http" || !parsed.username().is_empty() || parsed.password().is_some() {
        bail!("{SESSION_URL_ENV} must be a plain http:// URL of the daemon's session listener");
    }
    // `AH_DAEMON_SESSION_URL` is the listener's `…/api/v1`, and the paths
    // this client calls start with `api/v1/`: take the listener's root, so
    // neither spelling doubles the prefix
    // (issues/2026-11-14-ah-history-in-a-daemon-launched-session-doubles-the-api-prefix.org,
    // closed).
    let base = ah_rest_server::data_auth::session_listener_root(&url)
        .with_context(|| format!("{SESSION_URL_ENV} is not a URL"))?;
    Ok(Some((base, Zeroizing::new(token.trim().to_string()))))
}

impl HistoryClient {
    /// Connect with the session's token inside a session, a connection-bound
    /// GUI token otherwise.
    pub async fn connect() -> Result<Self> {
        if let Some(client) = Self::session_only()? {
            return Ok(client);
        }
        Ok(Self {
            credential: Credential::Ui(DaemonUiClient::connect().await?),
        })
    }

    /// The session's client, `None` outside a session (see
    /// [`session_credentials_from_env`]).
    pub fn session_only() -> Result<Option<Self>> {
        let Some((base, token)) = session_credentials_from_env()? else {
            return Ok(None);
        };
        Ok(Some(Self::with_session(base, token)?))
    }

    /// A client presenting `token` to the session listener at `base`.
    pub fn with_session(base: String, token: Zeroizing<String>) -> Result<Self> {
        let http = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            // The session listener is on loopback (or the slirp host
            // address); a proxy configured for the agent's own traffic must
            // not see the token.
            .no_proxy()
            .build()
            .context("building the HTTP client")?;
        Ok(Self {
            credential: Credential::Session { base, token, http },
        })
    }

    /// Whether this client speaks for a session.
    pub fn is_session(&self) -> bool {
        matches!(self.credential, Credential::Session { .. })
    }

    /// `GET` `path_and_query` (relative to the daemon's root, e.g.
    /// `api/v1/history/sources`), returning the JSON body of a success.
    ///
    /// # Errors
    ///
    /// A [`HistoryCallError`] for a refusal; a transport error otherwise.
    pub async fn get(&self, path_and_query: &str) -> Result<Value> {
        self.call(reqwest::Method::GET, path_and_query, None).await
    }

    /// `POST` `path` with a JSON `body` (SDS9: `api/v1/history/sync`, which
    /// only a human UI may call; a session's client is refused here, before
    /// the daemon refuses it).
    ///
    /// # Errors
    ///
    /// Inside a session; a [`HistoryCallError`] for a refusal; a transport
    /// error otherwise.
    pub async fn post(&self, path: &str, body: &Value) -> Result<Value> {
        if self.is_session() {
            bail!("this command runs outside a session only: it is the user's to start");
        }
        self.call(reqwest::Method::POST, path, Some(body)).await
    }

    async fn call(
        &self,
        method: reqwest::Method,
        path_and_query: &str,
        json: Option<&Value>,
    ) -> Result<Value> {
        let (status, body) = match &self.credential {
            Credential::Session { base, token, http } => {
                let url = format!("{base}{}", path_and_query.trim_start_matches('/'));
                let mut request = http.request(method, &url);
                if let Some(json) = json {
                    request = request.json(json);
                }
                let response = request
                    .header(
                        "Authorization",
                        format!("AhSessionToken {}", token.as_str()),
                    )
                    .send()
                    .await
                    .context("calling the daemon's session listener")?;
                let status = response.status();
                let text = response.text().await.unwrap_or_default();
                (status, serde_json::from_str(&text).unwrap_or(Value::Null))
            }
            Credential::Ui(client) => client.request(method, path_and_query, json).await?,
        };
        if status.is_success() {
            return Ok(body);
        }
        let problem = body
            .get("type")
            .and_then(Value::as_str)
            .and_then(|kind| kind.rsplit('/').next())
            .unwrap_or_default()
            .to_string();
        let detail = body
            .get("detail")
            .and_then(Value::as_str)
            .map(str::to_string)
            .unwrap_or_else(|| format!("the daemon answered {status}"));
        Err(HistoryCallError {
            status: status.as_u16(),
            problem,
            detail,
        }
        .into())
    }
}

/// `raw` percent-encoded as one URL path segment: every byte except the
/// unreserved characters of RFC 3986 § 2.3 and `:` and `@`.
pub fn path_segment(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for byte in raw.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~' | b':' | b'@') {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// A query string from `pairs`, skipping absent values.
pub fn query_string(pairs: &[(&str, Option<String>)]) -> String {
    let mut serializer = url::form_urlencoded::Serializer::new(String::new());
    for (key, value) in pairs {
        if let Some(value) = value {
            serializer.append_pair(key, value);
        }
    }
    serializer.finish()
}
