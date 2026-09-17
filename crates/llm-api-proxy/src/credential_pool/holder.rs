// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Single-account Codex subscription holder. Reads the owner's native login on
//! every request. Optional holder-owned refresh is serialized and journaled;
//! rotating tokens are never exported to the pool or to borrowers.

use super::*;
use base64::Engine as _;

/// Local-only configuration; provider credentials never go into pool config.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CodexHolderConfig {
    /// Private native Codex auth.json owned by the account's refresh authority.
    pub auth_file: PathBuf,
    /// Pinned ChatGPT account ID; changing login identity must require reconfiguration.
    pub account_id: String,
    /// Opaque key authorizing the pool to call this holder.
    pub token_file: PathBuf,
    pub models: Vec<String>,
    pub request_timeout_seconds: u64,
    /// Make this holder the sole refresh authority for the native login file.
    /// Never enable while another application independently refreshes that file.
    #[serde(default)]
    pub manage_refresh: bool,
}

/// Authenticated single-account native Responses forwarder.
pub struct CodexCredentialHolder {
    config: CodexHolderConfig,
    token_hash: [u8; 32],
    client: reqwest::Client,
    endpoint: String,
    refresh_endpoint: String,
    refresh_mutex: tokio::sync::Mutex<()>,
    _auth_lock: File,
}

impl CodexCredentialHolder {
    /// Open the production holder. The provider endpoint cannot be overridden by
    /// config or HTTP input, and API-key billing is deliberately unsupported.
    pub fn open(config: CodexHolderConfig) -> anyhow::Result<Arc<Self>> {
        Self::open_with_endpoint(
            config,
            "https://chatgpt.com/backend-api/codex/responses".to_owned(),
        )
    }

    pub(super) fn open_with_endpoint(
        config: CodexHolderConfig,
        endpoint: String,
    ) -> anyhow::Result<Arc<Self>> {
        Self::open_with_endpoints(
            config,
            endpoint,
            "https://auth.openai.com/oauth/token".to_owned(),
        )
    }

    pub(super) fn open_with_endpoints(
        mut config: CodexHolderConfig,
        endpoint: String,
        refresh_endpoint: String,
    ) -> anyhow::Result<Arc<Self>> {
        ensure!(
            !config.account_id.is_empty() && !config.models.is_empty(),
            "Holder identity and models are required"
        );
        ensure!(
            (1..=3600).contains(&config.request_timeout_seconds),
            "Invalid holder timeout"
        );
        // Aliased paths must share the same refresh authority lock.
        config.auth_file = dunce::canonicalize(&config.auth_file)?;
        let token_hash = Sha256::digest(read_secret(&config.token_file)?.as_bytes()).into();
        let mut options = OpenOptions::new();
        options.read(true).write(true).create(true).truncate(false);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let auth_lock = options.open(config.auth_file.with_extension("holder.lock"))?;
        auth_lock
            .try_lock_exclusive()
            .context("A holder already owns this native login")?;
        let holder = Self {
            client: reqwest::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .no_proxy()
                .connect_timeout(Duration::from_secs(10))
                .timeout(Duration::from_secs(config.request_timeout_seconds))
                .build()?,
            config,
            token_hash,
            endpoint,
            refresh_endpoint,
            refresh_mutex: tokio::sync::Mutex::new(()),
            _auth_lock: auth_lock,
        };
        // Catch the common wrong-account/API-key configurations before listening.
        holder.native_headers()?;
        Ok(Arc::new(holder))
    }

    /// The only exposed route. Mount behind TLS when accessed across machines.
    pub fn router(self: &Arc<Self>) -> Router {
        Router::new()
            .route("/v1/responses", post(handle_holder))
            .layer(DefaultBodyLimit::max(MAX_REQUEST_BYTES))
            .with_state(self.clone())
    }

    /// Whether the request carries this holder's access key. Compares hashes of
    /// the high-entropy key, never raw secret prefixes.
    fn authorized(&self, headers: &HeaderMap) -> bool {
        headers
            .get("authorization")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.strip_prefix("Bearer "))
            .is_some_and(|token| {
                let digest: [u8; 32] = Sha256::digest(token.as_bytes()).into();
                digest == self.token_hash
            })
    }

    fn native_headers(&self) -> anyhow::Result<HeaderMap> {
        let value = self.read_native()?;
        self.headers_from_native(&value)
    }

    fn read_native(&self) -> anyhow::Result<serde_json::Value> {
        let value: serde_json::Value =
            serde_json::from_slice(&read_private_file(&self.config.auth_file, MAX_ERROR_BYTES)?)?;
        ensure!(
            matches!(
                value.get("auth_mode").and_then(|v| v.as_str()),
                Some("chatgpt" | "chatgptAuthTokens")
            ),
            "Holder requires a native ChatGPT subscription login"
        );
        let tokens = value.get("tokens").context("Missing native tokens")?;
        ensure!(
            tokens.get("account_id").and_then(|v| v.as_str())
                == Some(self.config.account_id.as_str()),
            "Holder login identity changed"
        );
        Ok(value)
    }

    fn headers_from_native(&self, value: &serde_json::Value) -> anyhow::Result<HeaderMap> {
        let tokens = value.get("tokens").context("Missing native tokens")?;
        let token = tokens
            .get("access_token")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .context("Missing native access token")?;
        let mut headers = HeaderMap::new();
        for (name, value) in crate::subscription_mode::build_openai_chatgpt_headers(
            token,
            Some(&self.config.account_id),
            &uuid::Uuid::new_v4().to_string(),
        ) {
            let name = axum::http::HeaderName::from_bytes(name.as_bytes())?;
            let mut value = HeaderValue::from_str(&value)?;
            value.set_sensitive(true);
            headers.insert(name, value);
        }
        Ok(headers)
    }

    fn journal_path(&self) -> PathBuf {
        self.config.auth_file.with_extension("refresh-pending.json")
    }

    fn fingerprint(value: &serde_json::Value) -> anyhow::Result<[u8; 32]> {
        Ok(Sha256::digest(serde_json::to_vec(value)?).into())
    }

    /// Reuse a concurrently refreshed token or perform exactly one refresh for
    /// the rejected token. Based on the native Codex refresh protocol:
    /// https://github.com/openai/codex/blob/main/codex-rs/login/src/auth/manager.rs
    /// A durable pre-request marker prevents retrying a possibly consumed refresh
    /// token after cancellation, an ambiguous transport failure, or a crash.
    async fn refresh_after_unauthorized(
        self: &Arc<Self>,
        rejected: &HeaderValue,
    ) -> anyhow::Result<HeaderMap> {
        ensure!(
            self.config.manage_refresh,
            "Holder does not own token refresh"
        );
        let _guard = self.refresh_mutex.lock().await;
        let read_holder = self.clone();
        let native = tokio::task::spawn_blocking(move || read_holder.read_native()).await??;
        let latest_headers = self.headers_from_native(&native)?;
        if latest_headers.get("authorization") != Some(rejected) {
            return Ok(latest_headers);
        }
        let fingerprint = Self::fingerprint(&native)?;
        let journal_holder = self.clone();
        tokio::task::spawn_blocking(move || -> anyhow::Result<()> {
            match std::fs::read(journal_holder.journal_path()) {
                Ok(bytes) => {
                    let previous: [u8; 32] = serde_json::from_slice(&bytes)?;
                    ensure!(
                        previous != fingerprint,
                        "Previous refresh is unresolved; sign in again"
                    );
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(e.into()),
            }
            atomic_json(&journal_holder.journal_path(), &fingerprint)
        })
        .await??;
        let refresh_token = native
            .pointer("/tokens/refresh_token")
            .and_then(|v| v.as_str())
            .filter(|v| !v.is_empty())
            .context("Native login has no refresh token")?;
        let sent = self
            .client
            .post(&self.refresh_endpoint)
            .json(&serde_json::json!({
                "client_id": "app_EMoamEEZ73f0CkXaXp7hrann",
                "grant_type": "refresh_token",
                "refresh_token": refresh_token
            }))
            .send()
            .await;
        let response = match sent {
            Ok(response) => response,
            Err(error) => {
                // The token service spends a refresh token only when it
                // receives it. A request that never connected (no network, a
                // failed DNS lookup, a refused connection or TLS handshake)
                // left the token unused, so the marker is cleared: otherwise an
                // internet drop at the moment of a refresh would demand a new
                // sign-in. Any later failure may have delivered the token, so
                // the marker stays.
                if error.is_connect() {
                    let journal = self.journal_path();
                    tokio::task::spawn_blocking(move || match std::fs::remove_file(journal) {
                        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
                        _ => Ok(()),
                    })
                    .await??;
                }
                return Err(error.into());
            }
        };
        ensure!(
            response.status().is_success(),
            "Native login refresh failed; sign in again"
        );
        let bytes = bounded_response(response).await?;
        let refreshed: serde_json::Value = serde_json::from_slice(&bytes)?;
        ensure!(
            refreshed
                .get("access_token")
                .and_then(|v| v.as_str())
                .is_some_and(|s| !s.is_empty()),
            "Refresh returned no access token"
        );
        if let Some(id_token) = refreshed.get("id_token").and_then(|v| v.as_str()) {
            let payload = id_token.split('.').nth(1).context("Invalid refreshed ID token")?;
            let claims: serde_json::Value = serde_json::from_slice(
                &base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(payload)?,
            )?;
            // The HTTPS token service authenticates this response. Reading its
            // claims here is an additional identity pin, not JWT verification.
            if let Some(account_id) = claims
                .get("https://api.openai.com/auth")
                .and_then(|v| v.get("chatgpt_account_id"))
                .and_then(|v| v.as_str())
            {
                ensure!(
                    account_id == self.config.account_id,
                    "Refreshed login identity changed"
                );
            }
        }
        let mut updated = native;
        for key in ["access_token", "refresh_token", "id_token"] {
            if let Some(value) = refreshed.get(key) {
                ensure!(
                    value.as_str().is_some_and(|s| !s.is_empty()),
                    "Invalid refreshed token"
                );
                updated["tokens"][key] = value.clone();
            }
        }
        updated["last_refresh"] = serde_json::Value::String(chrono::Utc::now().to_rfc3339());
        let persist_holder = self.clone();
        let updated = tokio::task::spawn_blocking(move || -> anyhow::Result<_> {
            let current = persist_holder.read_native()?;
            ensure!(
                Self::fingerprint(&current)? == fingerprint,
                "Native login changed during refresh; refusing overwrite"
            );
            atomic_json(&persist_holder.config.auth_file, &updated)?;
            std::fs::remove_file(persist_holder.journal_path())?;
            Ok(updated)
        })
        .await??;
        self.headers_from_native(&updated)
    }
}

/// Routing headers for the provider, from what the pool forwarded.
///
/// The native Codex header set names a `session_id`, which the backend reads
/// as the session for cache affinity. It used to be a fresh random ID on every
/// call, so each call looked like a new session. When the client supplied its
/// own session ID, that ID is used for both spellings instead.
fn upstream_routing_headers(pool_headers: &HeaderMap) -> HeaderMap {
    let mut routing = super::routing::forwarded_headers(pool_headers, false);
    if let Some(token) = super::routing::relayable_turn_state(pool_headers) {
        routing.insert(super::routing::TURN_STATE, token);
    }
    if let Some(session) = super::routing::session_id(pool_headers)
        .and_then(|session| HeaderValue::from_str(session).ok())
    {
        routing.insert("session_id", session);
    }
    routing
}

async fn handle_holder(
    State(holder): State<Arc<CodexCredentialHolder>>,
    request: Request,
) -> Response {
    // Only the router holds this key. Checking it before reading the body keeps
    // a holder reachable across machines from buffering strangers' requests.
    if !holder.authorized(request.headers()) {
        return failure(StatusCode::UNAUTHORIZED, "invalid_holder_key");
    }
    let (headers, body) = match buffer_body(request).await {
        Ok(parts) => parts,
        Err(refusal) => return refusal,
    };
    match forward_holder(holder, headers, body).await {
        Ok(response) => response,
        Err(_) => failure(StatusCode::SERVICE_UNAVAILABLE, "holder_unavailable"),
    }
}

/// Send an authorized request on to the provider with this holder's login.
async fn forward_holder(
    holder: Arc<CodexCredentialHolder>,
    headers: HeaderMap,
    body: Bytes,
) -> anyhow::Result<Response> {
    let value: serde_json::Value = match serde_json::from_slice(&body) {
        Ok(value) => value,
        Err(_) => return Ok(failure(StatusCode::BAD_REQUEST, "invalid_json")),
    };
    if !value
        .get("model")
        .and_then(|v| v.as_str())
        .is_some_and(|m| holder.config.models.iter().any(|allowed| allowed == m))
    {
        return Ok(failure(StatusCode::BAD_REQUEST, "model_not_allowed"));
    }
    let read_holder = holder.clone();
    let native_headers =
        tokio::task::spawn_blocking(move || read_holder.native_headers()).await??;
    // The pool has already chosen what may travel to this account; validate
    // again and send it on, so the provider keeps the thread's cache affinity.
    let mut routing_headers = upstream_routing_headers(&headers);
    if let Some(hint) = super::routing::routing_hint(&value) {
        routing_headers.insert("x-codex-routing-hint", hint);
    }
    let mut response = holder
        .client
        .post(&holder.endpoint)
        .headers(native_headers.clone())
        .headers(routing_headers.clone())
        .header("content-type", "application/json")
        .header("accept", "text/event-stream")
        .body(body.clone())
        .send()
        .await?;
    if response.status() == StatusCode::UNAUTHORIZED && holder.config.manage_refresh {
        // No successful model response has started, so retrying the exact body
        // with the same account's refreshed token cannot replay local tools.
        drop(response);
        let rejected =
            native_headers.get("authorization").context("Missing native authorization")?;
        let refreshed = holder.refresh_after_unauthorized(rejected).await?;
        response = holder
            .client
            .post(&holder.endpoint)
            .headers(refreshed)
            .headers(routing_headers)
            .header("content-type", "application/json")
            .header("accept", "text/event-stream")
            .body(body)
            .send()
            .await?;
    }
    let status = response.status();
    let headers = response.headers().clone();
    if status.is_success() {
        let mut downstream = Response::new(Body::from_stream(response.bytes_stream()));
        *downstream.status_mut() = status;
        downstream
            .headers_mut()
            .insert("cache-control", HeaderValue::from_static("no-store"));
        if let Some(value) = headers.get("content-type") {
            downstream.headers_mut().insert("content-type", value.clone());
        }
        // Relay only parsed capacity numbers so the pool (and ultimately an
        // operator) can see how much subscription allowance remains without
        // learning which account, plan or balance produced it.
        for (name, value) in super::request_policy::relay_usage(&headers) {
            downstream.headers_mut().insert(name, value);
        }
        if let Some(token) = super::routing::relayable_turn_state(&headers) {
            downstream.headers_mut().insert(super::routing::TURN_STATE, token);
        }
        return Ok(downstream);
    }
    let bytes = bounded_response(response).await?;
    // Preserve only the typed exhaustion/reset signal the pool needs. Provider
    // error messages can contain account or request details and are not relayed.
    if let Some(until) = quota_reset(status, &headers, &bytes, now_seconds()?, 60) {
        return Ok((
            status,
            axum::Json(serde_json::json!({
                "error": {"type": "usage_limit_reached", "resets_at": until}
            })),
        )
            .into_response());
    }
    let status = if status.is_redirection() {
        StatusCode::BAD_GATEWAY
    } else {
        status
    };
    let mut downstream = failure(status, "provider_rejected_request");
    if let Some(value) = headers.get("retry-after") {
        downstream.headers_mut().insert("retry-after", value.clone());
    }
    Ok(downstream)
}
