// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The remote proxy's answers on the token endpoint hosts of the logins it
//! refreshes (`auth.openai.com`, `auth.x.ai`, `authapi.ampcode.com`,
//! `platform.claude.com` (decision Q40), and `oauth2.googleapis.com` for agy's
//! Google login; `specs/Remote-LLM-Proxy-Placeholder-Logins.md` § What the device's
//! agent sees, "The agent's own refresh never reaches the provider",
//! decisions Q20, Q26 and Q32).
//!
//! A device whose agent uses a login this proxy holds runs the agent with a
//! placeholder login ([`ah_credentials::held_placeholder`]). Both agents still
//! refresh after a `401`, so their token endpoint hosts are intercepted like
//! the provider hosts, but **nothing on them is ever forwarded with a
//! credential**, and nothing a device sends there reaches the provider:
//!
//! - a refresh grant (`grant_type` `refresh_token`, JSON or form-encoded, on
//!   any path) carrying the placeholder refresh token is answered here: once
//!   the session's held account has a current token pair (a refresh in
//!   flight finishes first), `200` with a new placeholder pair
//!   ([`ah_credentials::held_placeholder::refresh_answer`]); when the held
//!   account needs a login, its `502` / `503` code instead, never `400
//!   invalid_grant` (Codex caches that as permanent, grok clears its login);
//! - a refresh grant carrying any other refresh token is refused with `403`
//!   [`DEVICE_REFRESH_TOKEN_REFUSED`] and not forwarded: a real refresh token
//!   on a device is a copy that should have been retired;
//! - a token-info lookup on `oauth2.googleapis.com` (`GET` or `POST
//!   /tokeninfo`, which Gemini CLI's client library sends once at start to
//!   check its stored login) of the session's placeholder access token is
//!   answered here from the placeholder
//!   ([`ah_credentials::held_placeholder::PlaceholderDescriptor::token_info`],
//!   decision Q48), once the session's account has a current token; one of
//!   any other token is refused with `403` [`AUTH_HOST_REFUSED`] and not
//!   forwarded;
//! - `GET` of the issuer's OpenID discovery document or JWKS is fetched from
//!   the issuer by the proxy, without any header of the agent's, and a
//!   `token_endpoint` (or `jwks_uri`) naming another host is rewritten to the
//!   same path on the issuer host, so the agent's refresh stays on an
//!   intercepted host;
//! - everything else (authorization, device-code, revocation, user info) is
//!   refused with `403` [`AUTH_HOST_REFUSED`]. A login is performed on the
//!   proxy host, never through the proxy.
//!
//! The hooks also refuse every request that would go upstream through the
//! shared MITM path ([`AuthHostHooks`]'s `rewrite_upstream_headers`), so a
//! request no rule answers can never be forwarded by accident.
//!
//! Refusals carry the remote proxy's JSON body `{"error", "message"}`. No
//! token is logged: log lines name the device, the capture session, the
//! account and the outcome.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use ah_credentials::held_placeholder::{PLACEHOLDER_REFRESH_TOKEN, refresh_answer};
use futures::future::BoxFuture;
use serde_json::Value;

use super::capture::CaptureSession;
use super::injection::{InjectionError, RemoteAccounts};
use crate::mitm::{MitmCapture, UpstreamHeaders, UpstreamRefusal, UpstreamRequestHooks};

/// Error code: a request to an auth host that is neither a placeholder
/// refresh nor the issuer's discovery document or JWKS.
pub const AUTH_HOST_REFUSED: &str = "remote_proxy_auth_host_refused";
/// Error code: a refresh grant carrying a refresh token other than the
/// placeholder.
pub const DEVICE_REFRESH_TOKEN_REFUSED: &str = "remote_proxy_device_refresh_token_refused";
/// Error code: the proxy's CA predates an auth host in its name constraints,
/// so an account whose placeholder refreshes there (a held Codex or grok
/// login, an agy Google login) cannot be served until the operator runs
/// `serve-remote rotate-ca` (decision Q26, per host since Q32).
pub const CA_ROTATION_REQUIRED: &str = "remote_proxy_ca_rotation_required";

/// How long the proxy waits for the issuer's discovery document or JWKS.
const ISSUER_FETCH_TIMEOUT: Duration = Duration::from_secs(10);
/// The largest discovery document or JWKS the proxy relays.
const ISSUER_DOCUMENT_LIMIT: usize = 256 * 1024;

/// Whether `host` is a token endpoint host of held logins.
pub fn is_auth_host(host: &str) -> bool {
    let host = crate::mitm::normalize_host(host);
    ah_domain_types::REMOTE_PROXY_AUTH_HOSTS.contains(&host.as_str())
}

/// What a request to an auth host asks for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum AuthRequest {
    /// A refresh grant carrying the placeholder refresh token.
    PlaceholderRefresh,
    /// A refresh grant carrying another refresh token.
    OtherRefresh,
    /// `GET` of the OpenID discovery document (or the OAuth authorization
    /// server metadata).
    Discovery,
    /// `GET` of the issuer's JWKS.
    Jwks,
    /// Google's token-info lookup (`GET` or `POST` of `/tokeninfo`), with
    /// the access token it asks about (`Authorization: Bearer`, else the
    /// `access_token` parameter of the query or the form body).
    TokenInfo(Option<String>),
    /// Anything else.
    Other,
}

/// The path of an origin-form target, without its query.
fn path_of(target: &str) -> &str {
    target.split(['?', '#']).next().unwrap_or("")
}

/// The value of header `name` (case-insensitive).
fn header<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(header, _)| header.eq_ignore_ascii_case(name))
        .map(|(_, value)| value.as_str())
}

/// The `grant_type` and `refresh_token` of a token request body: JSON (as
/// Codex sends it) or `application/x-www-form-urlencoded` (as grok sends it,
/// RFC 6749 §6). The content type decides when it names one of the two;
/// otherwise both parsings are tried.
fn grant_of(headers: &[(String, String)], body: &[u8]) -> Option<(String, Option<String>)> {
    let content_type = header(headers, "content-type").unwrap_or("").to_ascii_lowercase();
    let from_json = || {
        let value: Value = serde_json::from_slice(body).ok()?;
        let grant_type = value.get("grant_type")?.as_str()?.to_string();
        let refresh = value.get("refresh_token").and_then(Value::as_str).map(str::to_string);
        Some((grant_type, refresh))
    };
    let from_form = || {
        let text = std::str::from_utf8(body).ok()?;
        let url = reqwest::Url::parse(&format!("http://form.invalid/?{}", text.trim())).ok()?;
        let pairs: HashMap<String, String> =
            url.query_pairs().map(|(k, v)| (k.into_owned(), v.into_owned())).collect();
        let grant_type = pairs.get("grant_type")?.clone();
        Some((grant_type, pairs.get("refresh_token").cloned()))
    };
    if content_type.contains("json") {
        from_json()
    } else if content_type.contains("x-www-form-urlencoded") {
        from_form()
    } else {
        from_json().or_else(from_form)
    }
}

/// The paths of Google's token-info endpoint: `/tokeninfo` (what
/// `google-auth-library`'s `getTokenInfo` calls) and the versioned
/// spellings Google also serves.
const TOKEN_INFO_PATHS: [&str; 4] = [
    "/tokeninfo",
    "/oauth2/v1/tokeninfo",
    "/oauth2/v2/tokeninfo",
    "/oauth2/v3/tokeninfo",
];

/// The `access_token` parameter of a URL query or a form-encoded body.
fn access_token_parameter(encoded: &str) -> Option<String> {
    let url = reqwest::Url::parse(&format!("http://form.invalid/?{}", encoded.trim())).ok()?;
    url.query_pairs()
        .find(|(name, _)| name == "access_token")
        .map(|(_, value)| value.into_owned())
}

/// The access token a token-info lookup asks about.
fn token_info_subject(target: &str, headers: &[(String, String)], body: &[u8]) -> Option<String> {
    if let Some(bearer) = header(headers, "authorization").and_then(|value| {
        value
            .split_once(' ')
            .filter(|(scheme, _)| scheme.eq_ignore_ascii_case("bearer"))
            .map(|(_, token)| token.trim().to_string())
    }) {
        return Some(bearer);
    }
    target
        .split_once('?')
        .and_then(|(_, query)| access_token_parameter(query))
        .or_else(|| std::str::from_utf8(body).ok().and_then(access_token_parameter))
}

/// Classify a request to an auth host.
pub(crate) fn classify(
    method: &str,
    target: &str,
    headers: &[(String, String)],
    body: &[u8],
) -> AuthRequest {
    let path = path_of(target);
    if (method.eq_ignore_ascii_case("GET") || method.eq_ignore_ascii_case("POST"))
        && TOKEN_INFO_PATHS.contains(&path)
    {
        return AuthRequest::TokenInfo(token_info_subject(target, headers, body));
    }
    if method.eq_ignore_ascii_case("GET") {
        if matches!(
            path,
            "/.well-known/openid-configuration" | "/.well-known/oauth-authorization-server"
        ) {
            return AuthRequest::Discovery;
        }
        let last = path.rsplit('/').next().unwrap_or("");
        if matches!(last, "jwks" | "jwks.json") {
            return AuthRequest::Jwks;
        }
        return AuthRequest::Other;
    }
    if method.eq_ignore_ascii_case("POST") {
        if let Some((grant_type, refresh)) = grant_of(headers, body) {
            if grant_type == "refresh_token" {
                return if refresh.as_deref().map(str::trim) == Some(PLACEHOLDER_REFRESH_TOKEN) {
                    AuthRequest::PlaceholderRefresh
                } else {
                    AuthRequest::OtherRefresh
                };
            }
        }
    }
    AuthRequest::Other
}

/// A JSON answer of the auth host (`UpstreamRefusal` is the MITM path's
/// locally answered response).
fn json_answer(status: u16, body: String) -> UpstreamRefusal {
    UpstreamRefusal {
        status,
        retry_after_secs: None,
        content_type: "application/json",
        body,
    }
}

/// A refusal `{"error": code, "message": message}`.
fn refusal(status: u16, code: &str, message: &str) -> UpstreamRefusal {
    json_answer(
        status,
        serde_json::json!({ "error": code, "message": message }).to_string(),
    )
}

/// The refusal of an [`InjectionError`] (its status, `Retry-After` and body).
fn injection_refusal(error: &InjectionError) -> UpstreamRefusal {
    UpstreamRefusal {
        status: error.http_status(),
        retry_after_secs: error.retry_after_secs(),
        content_type: "application/json",
        body: error.json_body(),
    }
}

/// The issuers' real origins (or their `--route` overrides), and the client
/// the proxy fetches discovery documents and JWKS with.
#[derive(Debug, Clone)]
pub(crate) struct IssuerUpstream {
    client: reqwest::Client,
    bases: HashMap<String, reqwest::Url>,
}

impl IssuerUpstream {
    /// Upstreams for the auth hosts: `https://<host>` unless `overrides`
    /// names another base for it; trusting the public web PKI and, when
    /// given, `extra_root_ca_pem` (a simulated provider's CA).
    pub(crate) fn new(
        overrides: &HashMap<String, String>,
        extra_root_ca_pem: Option<&[u8]>,
    ) -> anyhow::Result<Self> {
        // Tests set the outbound guard (`ah_credentials::outbound_guard`).
        let mut builder = ah_credentials::outbound_guard::guard(
            reqwest::Client::builder()
                .use_rustls_tls()
                .no_proxy()
                .redirect(reqwest::redirect::Policy::none())
                .timeout(ISSUER_FETCH_TIMEOUT),
        );
        if let Some(pem) = extra_root_ca_pem {
            for certificate in reqwest::Certificate::from_pem_bundle(pem)? {
                builder = builder.add_root_certificate(certificate);
            }
        }
        let mut bases = HashMap::new();
        for host in ah_domain_types::REMOTE_PROXY_AUTH_HOSTS {
            let base = overrides.get(host).cloned().unwrap_or_else(|| format!("https://{host}"));
            bases.insert(host.to_string(), reqwest::Url::parse(&base)?);
        }
        Ok(Self {
            client: builder.build()?,
            bases,
        })
    }

    /// `GET` `target` (an origin-form path and query) from `host`'s
    /// upstream, with no header of the agent's. The status and the body,
    /// capped at [`ISSUER_DOCUMENT_LIMIT`].
    async fn get(&self, host: &str, target: &str) -> anyhow::Result<(u16, Vec<u8>)> {
        let base = self
            .bases
            .get(host)
            .ok_or_else(|| anyhow::anyhow!("{host} is not an auth host"))?;
        let mut url = base.clone();
        let base_path = base.path().trim_end_matches('/');
        let (path, query) = match target.split_once('?') {
            Some((path, query)) => (path, Some(query)),
            None => (target, None),
        };
        url.set_path(&format!("{base_path}{path}"));
        url.set_query(query);
        let response = self.client.get(url).header("accept", "application/json").send().await?;
        let status = response.status().as_u16();
        let body = response.bytes().await?;
        if body.len() > ISSUER_DOCUMENT_LIMIT {
            anyhow::bail!("the issuer's document is larger than {ISSUER_DOCUMENT_LIMIT} bytes");
        }
        Ok((status, body.to_vec()))
    }
}

/// `document`, a discovery document of the issuer at `issuer_host`, with
/// `token_endpoint` and `jwks_uri` moved to the same path on `issuer_host`
/// when they name another host, so the agent's next requests stay on an
/// intercepted host.
pub(crate) fn rewrite_discovery(mut document: Value, issuer_host: &str) -> Value {
    for field in ["token_endpoint", "jwks_uri"] {
        let Some(url) = document.get(field).and_then(Value::as_str) else {
            continue;
        };
        let Ok(parsed) = reqwest::Url::parse(url) else {
            continue;
        };
        let same_origin = parsed.scheme() == "https"
            && parsed.host_str().is_some_and(|host| host.eq_ignore_ascii_case(issuer_host))
            && parsed.port().is_none();
        if same_origin {
            continue;
        }
        let mut rewritten = format!("https://{issuer_host}{}", parsed.path());
        if let Some(query) = parsed.query() {
            rewritten.push('?');
            rewritten.push_str(query);
        }
        document[field] = Value::String(rewritten);
    }
    document
}

/// The hooks of a connection to an auth host: every request is answered by
/// the proxy ([`UpstreamRequestHooks::answer_locally`]); none is forwarded.
pub(crate) struct AuthHostHooks {
    session: Arc<CaptureSession>,
    /// The proxy's accounts: the session's bound account is resolved
    /// through them, so one removed or made inactive moves an unnamed
    /// session here too (decision Q118).
    accounts: Arc<RemoteAccounts>,
    device_id: String,
    issuers: Arc<IssuerUpstream>,
}

impl AuthHostHooks {
    pub(crate) fn new(
        session: Arc<CaptureSession>,
        accounts: Arc<RemoteAccounts>,
        device_id: String,
        issuers: Arc<IssuerUpstream>,
    ) -> Self {
        Self {
            session,
            accounts,
            device_id,
            issuers,
        }
    }

    /// The account the session selects, for log lines.
    fn account_label(&self) -> String {
        self.session
            .selection()
            .account
            .clone()
            .unwrap_or_else(|| "<host default>".to_string())
    }

    /// Answer a refresh grant carrying the placeholder on `origin_host`: the
    /// session's account's current token is obtained (refreshed first when
    /// due), then a placeholder pair is returned. Only an account whose
    /// placeholder refreshes on `origin_host` is answered.
    async fn answer_placeholder_refresh(&self, origin_host: &str) -> UpstreamRefusal {
        let credential = match self.accounts.bound_credential(&self.session).await {
            Ok(credential) => credential,
            Err(error) => {
                tracing::info!(
                    device_id = %self.device_id,
                    capture_session_id = %self.session.id(),
                    account = %self.account_label(),
                    code = error.code(),
                    "answered a placeholder refresh with the held account's failure"
                );
                return injection_refusal(&error);
            }
        };
        let host = crate::mitm::normalize_host(origin_host);
        let refreshes_here = credential
            .placeholder()
            .is_some_and(|placeholder| placeholder.auth_host() == Some(host.as_str()));
        if !refreshes_here {
            tracing::info!(
                device_id = %self.device_id,
                capture_session_id = %self.session.id(),
                account = %credential.account_name(),
                host = %host,
                "refused a placeholder refresh: the session's account is not a login the proxy \
                 refreshes on this host"
            );
            return refusal(
                403,
                AUTH_HOST_REFUSED,
                &format!(
                    "the proxy host's account {:?} is not a login it refreshes on {host}, so \
                     there is nothing to refresh",
                    credential.account_name()
                ),
            );
        }
        match credential.for_request().await {
            Ok(_) => {
                tracing::info!(
                    device_id = %self.device_id,
                    capture_session_id = %self.session.id(),
                    account = %credential.account_name(),
                    "answered a device agent's placeholder refresh; nothing was forwarded"
                );
                // The placeholder's own answer: Claude Code also stores the
                // answer's `scope` as its login's scopes (Q40).
                let answer = credential.placeholder().map_or_else(
                    || refresh_answer(chrono::Utc::now()),
                    |placeholder| placeholder.refresh_answer(chrono::Utc::now()),
                );
                json_answer(200, answer.to_string())
            }
            Err(error) => {
                tracing::info!(
                    device_id = %self.device_id,
                    capture_session_id = %self.session.id(),
                    account = %credential.account_name(),
                    code = error.code(),
                    "answered a placeholder refresh with the held account's failure"
                );
                injection_refusal(&error)
            }
        }
    }

    /// Answer a token-info lookup of `token` on `origin_host`: from the
    /// session's placeholder when `token` is one of its placeholder access
    /// tokens and the session's account is a Google login the proxy can
    /// serve now; refused otherwise. Nothing is forwarded.
    async fn answer_token_info(&self, origin_host: &str, token: Option<&str>) -> UpstreamRefusal {
        let refused = |reason: &str| {
            tracing::info!(
                device_id = %self.device_id,
                capture_session_id = %self.session.id(),
                account = %self.account_label(),
                host = %origin_host,
                reason,
                "refused a token-info lookup; it was not forwarded"
            );
            refusal(
                403,
                AUTH_HOST_REFUSED,
                "the remote LLM proxy answers token-info lookups of its own placeholder tokens \
                 only; nothing was forwarded",
            )
        };
        let Some(token) =
            token.filter(|token| ah_credentials::held_placeholder::is_placeholder_token(token))
        else {
            return refused("not a placeholder token");
        };
        let credential = match self.accounts.bound_credential(&self.session).await {
            Ok(credential) => credential,
            Err(error) => return injection_refusal(&error),
        };
        let host = crate::mitm::normalize_host(origin_host);
        let Some(placeholder) = credential
            .placeholder()
            .filter(|placeholder| placeholder.auth_host() == Some(host.as_str()))
        else {
            return refused("the session's account is not a Google login");
        };
        // The account must be servable now (a revoked login answers its own
        // code here, before the agent starts its turn).
        if let Err(error) = credential.for_request().await {
            return injection_refusal(&error);
        }
        match placeholder.token_info(token, chrono::Utc::now()) {
            Some(info) => {
                tracing::info!(
                    device_id = %self.device_id,
                    capture_session_id = %self.session.id(),
                    account = %credential.account_name(),
                    "answered a device agent's token-info lookup of its placeholder; nothing \
                     was forwarded"
                );
                json_answer(200, info.to_string())
            }
            None => refused("the session's placeholder has no token-info answer"),
        }
    }

    /// Fetch the issuer's discovery document or JWKS for the device.
    async fn answer_issuer_document(
        &self,
        origin_host: &str,
        target: &str,
        discovery: bool,
    ) -> UpstreamRefusal {
        match self.issuers.get(origin_host, target).await {
            Ok((status, body)) if (200..300).contains(&status) && discovery => {
                match serde_json::from_slice::<Value>(&body) {
                    Ok(document) => {
                        json_answer(200, rewrite_discovery(document, origin_host).to_string())
                    }
                    Err(_) => refusal(
                        502,
                        "remote_proxy_upstream_unavailable",
                        "the issuer's discovery document does not parse",
                    ),
                }
            }
            Ok((status, body)) => json_answer(status, String::from_utf8_lossy(&body).into_owned()),
            Err(error) => {
                tracing::info!(
                    host = %origin_host,
                    error = %format!("{error:#}"),
                    "cannot fetch the issuer's document"
                );
                refusal(
                    502,
                    "remote_proxy_upstream_unavailable",
                    "the issuer cannot be reached from the proxy host",
                )
            }
        }
    }
}

impl UpstreamRequestHooks for AuthHostHooks {
    fn rewrite_upstream_url(&self, _url: &mut reqwest::Url) {}

    fn answer_locally<'a>(
        &'a self,
        origin_host: &'a str,
        method: &'a str,
        target: &'a str,
        headers: &'a [(String, String)],
        body: &'a [u8],
    ) -> BoxFuture<'a, Option<UpstreamRefusal>> {
        Box::pin(async move {
            if let Err(error) = self.session.touch() {
                return Some(refusal(502, error.code(), &error.to_string()));
            }
            let answer = match classify(method, target, headers, body) {
                AuthRequest::PlaceholderRefresh => {
                    self.answer_placeholder_refresh(origin_host).await
                }
                AuthRequest::OtherRefresh => {
                    tracing::warn!(
                        device_id = %self.device_id,
                        capture_session_id = %self.session.id(),
                        account = %self.account_label(),
                        host = %origin_host,
                        "refused a device's refresh grant carrying a real refresh token; it was \
                         not forwarded. The device holds a copy of a login that should have been \
                         retired"
                    );
                    refusal(
                        403,
                        DEVICE_REFRESH_TOKEN_REFUSED,
                        "this device presented a refresh token other than the proxy's \
                         placeholder; it was not forwarded. Retire the device's copy of the login \
                         (`ah credentials pull`, or move the agent's own login file away) and \
                         launch through the proxy again",
                    )
                }
                AuthRequest::Discovery | AuthRequest::Jwks
                    if !self.accounts.source.settings().interventions.answer_auth =>
                {
                    refusal(
                        403,
                        super::injection::AUTH_ANSWERS_DISABLED,
                        "the proxy host's configuration turns off its answers to the agent's \
                         own auth requests (answer-auth = false)",
                    )
                }
                AuthRequest::Discovery => {
                    self.answer_issuer_document(origin_host, target, true).await
                }
                AuthRequest::Jwks => self.answer_issuer_document(origin_host, target, false).await,
                AuthRequest::TokenInfo(token) => {
                    self.answer_token_info(origin_host, token.as_deref()).await
                }
                AuthRequest::Other => {
                    tracing::info!(
                        device_id = %self.device_id,
                        capture_session_id = %self.session.id(),
                        host = %origin_host,
                        method = %method,
                        path = %path_of(target),
                        "refused a login request to an auth host"
                    );
                    refusal(
                        403,
                        AUTH_HOST_REFUSED,
                        "the remote LLM proxy answers only placeholder refreshes and the issuer's \
                         discovery document on this host; log in on the proxy host instead",
                    )
                }
            };
            self.session.record_local_answer(
                method,
                origin_host,
                target,
                answer.status,
                body.len(),
                answer.body.len(),
                &self.account_label(),
            );
            Some(answer)
        })
    }

    fn rewrite_upstream_headers<'a>(
        &'a self,
        _origin_host: &'a str,
        _headers: &'a [(String, String)],
    ) -> BoxFuture<'a, Result<UpstreamHeaders, UpstreamRefusal>> {
        // Every request is answered by `answer_locally`; one that reached
        // the forwarding path (a WebSocket upgrade) is refused, never sent.
        Box::pin(async move {
            Err(refusal(
                403,
                AUTH_HOST_REFUSED,
                "the remote LLM proxy forwards nothing to this host",
            ))
        })
    }

    fn observe_upstream_status<'a>(
        &'a self,
        _origin_host: &'a str,
        _status: u16,
        _attempt: crate::mitm::UpstreamAttempt<'a>,
    ) -> BoxFuture<'a, ()> {
        Box::pin(async {})
    }

    fn record_exchange(&self, capture: &MitmCapture, _detour: Option<&str>, _login_rejected: bool) {
        // An auth host's exchange is a login's own refresh, not an agent
        // request whose login the provider refused.
        self.session.record_exchange(capture, &self.account_label(), false);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn headers(content_type: &str) -> Vec<(String, String)> {
        vec![("content-type".to_string(), content_type.to_string())]
    }

    #[test]
    fn refresh_grants_are_classified_by_their_refresh_token_in_both_encodings() {
        // (request headers, request body, expected classification)
        type Case<'a> = (&'a [(String, String)], &'a str, AuthRequest);
        let json = headers("application/json");
        let form = headers("application/x-www-form-urlencoded");
        let cases: &[Case<'_>] = &[
            (
                &json,
                r#"{"client_id":"c","grant_type":"refresh_token","refresh_token":"ah-proxy-managed"}"#,
                AuthRequest::PlaceholderRefresh,
            ),
            (
                &json,
                r#"{"grant_type":"refresh_token","refresh_token":"real-token"}"#,
                AuthRequest::OtherRefresh,
            ),
            (
                &form,
                "grant_type=refresh_token&refresh_token=ah-proxy-managed&client_id=c",
                AuthRequest::PlaceholderRefresh,
            ),
            (
                &form,
                "grant_type=refresh_token&refresh_token=real&client_id=c",
                AuthRequest::OtherRefresh,
            ),
            // No content type: both parsings are tried.
            (
                &[],
                "grant_type=refresh_token&refresh_token=ah-proxy-managed",
                AuthRequest::PlaceholderRefresh,
            ),
            // A refresh grant without a token is not the placeholder.
            (&form, "grant_type=refresh_token", AuthRequest::OtherRefresh),
            // Other grants (a login) are refused.
            (
                &form,
                "grant_type=authorization_code&code=x",
                AuthRequest::Other,
            ),
            (
                &form,
                "grant_type=urn:ietf:params:oauth:grant-type:device_code&device_code=x",
                AuthRequest::Other,
            ),
            (&json, "not json", AuthRequest::Other),
        ];
        for (headers, body, expected) in cases {
            assert_eq!(
                classify("POST", "/oauth/token", headers, body.as_bytes()),
                *expected,
                "{body}"
            );
        }
        // Any path: the grant decides.
        assert_eq!(
            classify(
                "POST",
                "/any/path?x=1",
                &form,
                b"grant_type=refresh_token&refresh_token=ah-proxy-managed"
            ),
            AuthRequest::PlaceholderRefresh
        );
    }

    #[test]
    fn only_discovery_and_jwks_gets_are_fetched() {
        for (method, target, expected) in [
            (
                "GET",
                "/.well-known/openid-configuration",
                AuthRequest::Discovery,
            ),
            (
                "GET",
                "/.well-known/oauth-authorization-server",
                AuthRequest::Discovery,
            ),
            ("GET", "/.well-known/jwks.json", AuthRequest::Jwks),
            ("GET", "/oauth2/jwks?kid=1", AuthRequest::Jwks),
            ("GET", "/oauth2/authorize?client_id=x", AuthRequest::Other),
            ("GET", "/oauth2/userinfo", AuthRequest::Other),
            ("POST", "/oauth2/revoke", AuthRequest::Other),
            ("POST", "/oauth2/device/code", AuthRequest::Other),
            (
                "POST",
                "/.well-known/openid-configuration",
                AuthRequest::Other,
            ),
        ] {
            assert_eq!(
                classify(method, target, &[], b""),
                expected,
                "{method} {target}"
            );
        }
    }

    /// Decision Q48: Gemini CLI's token-info lookup is recognised in each
    /// way the token can travel; other Google paths stay refused.
    #[test]
    fn token_info_lookups_name_the_token_they_ask_about() {
        let bearer = vec![("Authorization".to_string(), "Bearer tok-1".to_string())];
        assert_eq!(
            classify("POST", "/tokeninfo", &bearer, b""),
            AuthRequest::TokenInfo(Some("tok-1".into()))
        );
        assert_eq!(
            classify("GET", "/oauth2/v3/tokeninfo?access_token=tok-2", &[], b""),
            AuthRequest::TokenInfo(Some("tok-2".into()))
        );
        assert_eq!(
            classify(
                "POST",
                "/tokeninfo",
                &headers("application/x-www-form-urlencoded"),
                b"access_token=tok-3"
            ),
            AuthRequest::TokenInfo(Some("tok-3".into()))
        );
        assert_eq!(
            classify("POST", "/tokeninfo", &[], b""),
            AuthRequest::TokenInfo(None)
        );
        assert_eq!(
            classify("DELETE", "/tokeninfo", &[], b""),
            AuthRequest::Other
        );
        assert_eq!(
            classify("POST", "/revoke", &bearer, b""),
            AuthRequest::Other
        );
    }

    #[test]
    fn discovery_endpoints_on_other_hosts_move_to_the_issuer_host() {
        let document = serde_json::json!({
            "issuer": "https://auth.x.ai",
            "token_endpoint": "https://127.0.0.1:4443/oauth2/token?x=1",
            "jwks_uri": "https://auth.x.ai/.well-known/jwks.json",
            "authorization_endpoint": "https://elsewhere.example/authorize",
        });
        let rewritten = rewrite_discovery(document, "auth.x.ai");
        assert_eq!(
            rewritten["token_endpoint"],
            "https://auth.x.ai/oauth2/token?x=1"
        );
        assert_eq!(
            rewritten["jwks_uri"],
            "https://auth.x.ai/.well-known/jwks.json"
        );
        // Endpoints the proxy refuses anyway are left as they are.
        assert_eq!(
            rewritten["authorization_endpoint"],
            "https://elsewhere.example/authorize"
        );
        let plain = rewrite_discovery(
            serde_json::json!({ "token_endpoint": "http://auth.x.ai/t" }),
            "auth.x.ai",
        );
        assert_eq!(plain["token_endpoint"], "https://auth.x.ai/t");
    }

    #[test]
    fn auth_hosts_are_recognised_in_any_spelling() {
        assert!(is_auth_host("auth.openai.com"));
        assert!(is_auth_host("AUTH.X.AI."));
        assert!(!is_auth_host("api.x.ai"));
    }
}
