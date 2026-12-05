// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The non-interactive core of the department SaaS connectors' OAuth2
//! credentials (Department SaaS Connectors M2): the provider profiles, the
//! sealed [`OAuthBundle`], and the token-endpoint client that refreshes it
//! (RFC 6749 §6).
//!
//! It lives here, outside the CLI, because every process that binds a
//! connector credential needs it, not only the one that signs in: the egress
//! broker's binding load ([`crate::connector_binding`]) reads the sealed bundle
//! and refreshes it, and so will the out-of-uid connector broker service of
//! `specs/Department-SaaS-Connectors.md` § "The out-of-uid broker for
//! connector hosts (M8)", which is not `ah`. The interactive acquisition flows
//! (Authorization Code + PKCE, the device grant) and the operator prompt
//! discipline stay in `ah-cli`'s `credentials::service_oauth`, which re-exports
//! everything here under its old paths.
//!
//! # Provider profiles are configuration, not verified fact
//!
//! The endpoint URLs, default scopes and egress hosts in [`PROFILES`] are taken
//! from each provider's public OAuth documentation (linked on the entries) and
//! have **not** been exercised against the live providers: doing so needs a
//! registered OAuth application per provider, which has not been approved. The
//! tests drive the flows against local mock issuers only.

use std::fmt;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use ah_domain_types::egress_host::validate_egress_host;
use anyhow::{Context as _, Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use zeroize::Zeroize;

/// The `schema` value of a sealed OAuth bundle.
pub const OAUTH_BUNDLE_SCHEMA: &str = "ah.service_credential.oauth.v1";

/// Each HTTP request's own limit.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

/// How a provider wants the OAuth client authenticated at its token endpoint
/// (RFC 6749 §2.3.1).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ClientAuth {
    /// `client_id` (and `client_secret`) as form fields.
    Body,
    /// HTTP Basic with `client_id:client_secret` (Intuit requires this).
    Basic,
}

impl ClientAuth {
    /// The spelling stored in the bundle.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Body => "body",
            Self::Basic => "basic",
        }
    }

    /// Parse the bundle spelling.
    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "body" => Some(Self::Body),
            "basic" => Some(Self::Basic),
            _ => None,
        }
    }
}

/// The wire dialect of a provider's device-authorization grant.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DeviceDialect {
    /// RFC 8628: a separate device-authorization endpoint, polled with
    /// `grant_type=urn:ietf:params:oauth:grant-type:device_code`.
    Rfc8628,
    /// Salesforce: the token endpoint with `response_type=device_code`, polled
    /// with `grant_type=device`.
    Salesforce,
}

/// What `ah credentials add --service <svc>` needs to know about one OAuth2
/// provider.
#[derive(Debug)]
pub struct ProviderProfile {
    /// The `--service` name.
    pub service: &'static str,
    /// Authorization endpoint (PKCE flow).
    pub authorize_url: &'static str,
    /// Token endpoint (code exchange and refresh).
    pub token_url: &'static str,
    /// Device-authorization endpoint, when the provider has the grant.
    pub device_url: Option<(&'static str, DeviceDialect)>,
    /// Scopes requested when `--scope` is not given: read-only by default, in
    /// keeping with the connector's read-only default tier.
    pub default_scopes: &'static [&'static str],
    /// The API hosts the access token may be sent to, sealed with the
    /// credential. Empty when the host is per-tenant and must be supplied with
    /// `--egress-host`.
    pub default_egress_hosts: &'static [&'static str],
    /// Why `--egress-host` is required, for providers whose API host is per
    /// tenant (Salesforce My Domain, DocuSign account base URI).
    pub tenant_host_hint: Option<&'static str>,
    /// Extra authorization-request parameters (Google needs
    /// `access_type=offline` to issue a refresh token at all).
    pub extra_authorize_params: &'static [(&'static str, &'static str)],
    /// How the client authenticates at the token endpoint.
    pub client_auth: ClientAuth,
    /// Where the provider documents the above.
    pub docs: &'static str,
}

/// The seven OAuth2 department connectors.
pub const PROFILES: &[ProviderProfile] = &[
    ProviderProfile {
        service: "quickbooks",
        authorize_url: "https://appcenter.intuit.com/connect/oauth2",
        token_url: "https://oauth.platform.intuit.com/oauth2/v1/tokens/bearer",
        device_url: None,
        default_scopes: &["com.intuit.quickbooks.accounting"],
        default_egress_hosts: &["quickbooks.api.intuit.com"],
        tenant_host_hint: None,
        extra_authorize_params: &[],
        client_auth: ClientAuth::Basic,
        docs: "https://developer.intuit.com/app/developer/qbo/docs/develop/authentication-and-authorization/oauth-2.0",
    },
    ProviderProfile {
        service: "xero",
        authorize_url: "https://login.xero.com/identity/connect/authorize",
        token_url: "https://identity.xero.com/connect/token",
        device_url: None,
        default_scopes: &[
            "offline_access",
            "accounting.transactions.read",
            "accounting.reports.read",
            "accounting.contacts.read",
            "accounting.settings.read",
        ],
        default_egress_hosts: &["api.xero.com"],
        tenant_host_hint: None,
        extra_authorize_params: &[],
        client_auth: ClientAuth::Basic,
        docs: "https://developer.xero.com/documentation/guides/oauth2/pkce-flow",
    },
    ProviderProfile {
        service: "hubspot",
        authorize_url: "https://app.hubspot.com/oauth/authorize",
        token_url: "https://api.hubapi.com/oauth/v1/token",
        device_url: None,
        default_scopes: &[
            "crm.objects.contacts.read",
            "crm.objects.companies.read",
            "crm.objects.deals.read",
        ],
        default_egress_hosts: &["api.hubapi.com"],
        tenant_host_hint: None,
        extra_authorize_params: &[],
        client_auth: ClientAuth::Body,
        docs: "https://developers.hubspot.com/docs/api/oauth-quickstart-guide",
    },
    ProviderProfile {
        service: "salesforce",
        authorize_url: "https://login.salesforce.com/services/oauth2/authorize",
        token_url: "https://login.salesforce.com/services/oauth2/token",
        device_url: Some((
            "https://login.salesforce.com/services/oauth2/token",
            DeviceDialect::Salesforce,
        )),
        default_scopes: &["api", "refresh_token"],
        default_egress_hosts: &[],
        tenant_host_hint: Some(
            "Salesforce serves the API from your My Domain host (for example acme.my.salesforce.com)",
        ),
        extra_authorize_params: &[],
        client_auth: ClientAuth::Body,
        docs: "https://help.salesforce.com/s/articleView?id=sf.remoteaccess_oauth_web_server_flow.htm",
    },
    ProviderProfile {
        service: "google-workspace",
        authorize_url: "https://accounts.google.com/o/oauth2/v2/auth",
        token_url: "https://oauth2.googleapis.com/token",
        device_url: Some((
            "https://oauth2.googleapis.com/device/code",
            DeviceDialect::Rfc8628,
        )),
        default_scopes: &[
            "https://www.googleapis.com/auth/drive.readonly",
            "https://www.googleapis.com/auth/documents.readonly",
            // The `google-workspace-docs` connector also reads Sheets ranges.
            "https://www.googleapis.com/auth/spreadsheets.readonly",
        ],
        default_egress_hosts: &[
            "www.googleapis.com",
            "docs.googleapis.com",
            "drive.googleapis.com",
            "sheets.googleapis.com",
        ],
        tenant_host_hint: None,
        extra_authorize_params: &[("access_type", "offline"), ("prompt", "consent")],
        client_auth: ClientAuth::Body,
        docs: "https://developers.google.com/identity/protocols/oauth2/native-app",
    },
    ProviderProfile {
        service: "google-analytics",
        authorize_url: "https://accounts.google.com/o/oauth2/v2/auth",
        token_url: "https://oauth2.googleapis.com/token",
        device_url: Some((
            "https://oauth2.googleapis.com/device/code",
            DeviceDialect::Rfc8628,
        )),
        default_scopes: &[
            "https://www.googleapis.com/auth/analytics.readonly",
            "https://www.googleapis.com/auth/webmasters.readonly",
        ],
        default_egress_hosts: &[
            "analyticsdata.googleapis.com",
            "analyticsadmin.googleapis.com",
            "searchconsole.googleapis.com",
            "www.googleapis.com",
        ],
        tenant_host_hint: None,
        extra_authorize_params: &[("access_type", "offline"), ("prompt", "consent")],
        client_auth: ClientAuth::Body,
        docs: "https://developers.google.com/identity/protocols/oauth2/native-app",
    },
    ProviderProfile {
        service: "docusign",
        authorize_url: "https://account.docusign.com/oauth/auth",
        token_url: "https://account.docusign.com/oauth/token",
        device_url: None,
        default_scopes: &["signature", "extended"],
        default_egress_hosts: &[],
        tenant_host_hint: Some(
            "DocuSign serves the API from your account's base URI host (for example na3.docusign.net)",
        ),
        extra_authorize_params: &[],
        client_auth: ClientAuth::Basic,
        docs: "https://developers.docusign.com/platform/auth/authcode/",
    },
];

/// The profile for a `--service` name, if it is one of the OAuth2 connectors.
pub fn profile_for(service: &str) -> Option<&'static ProviderProfile> {
    PROFILES.iter().find(|profile| profile.service == service)
}

/// Seconds since the Unix epoch.
pub fn now_unix() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// The host of an `https` URL, for the token-host list a broker policy needs.
pub fn url_host(url: &str) -> Option<String> {
    url::Url::parse(url)
        .ok()
        .and_then(|u| u.host_str().map(str::to_ascii_lowercase))
}

/// The sealed OAuth2 token bundle.
///
/// `Debug` never prints a secret; every secret field is zeroized on drop. The
/// refresh token is a field of this type and of nothing the sandbox is given.
#[derive(Clone, Deserialize, Serialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct OAuthBundle {
    /// Always [`OAUTH_BUNDLE_SCHEMA`].
    pub schema: String,
    /// The current access token. Also stored as the credential's `secret`, so
    /// that a reader that knows only service credentials sees the least
    /// powerful token.
    pub access_token: String,
    /// The refresh token, when the issuer granted offline access.
    pub refresh_token: Option<String>,
    /// When `access_token` expires, Unix seconds.
    pub expires_at: Option<u64>,
    /// The API hosts the access token may be sent to (exact, lowercase).
    pub allowed_egress_hosts: Vec<String>,
    /// The issuer's token endpoint, used to refresh.
    pub token_url: String,
    /// The OAuth client id of the application the grant was issued to.
    pub client_id: String,
    /// The OAuth client secret, for confidential clients.
    pub client_secret: Option<String>,
    /// `body` or `basic` ([`ClientAuth`]).
    pub client_auth: String,
    /// The scopes granted.
    pub scopes: Vec<String>,
    /// QuickBooks' company id (`realmId`), echoed on the redirect.
    pub realm_id: Option<String>,
}

impl fmt::Debug for OAuthBundle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        const R: &str = "«redacted»";
        f.debug_struct("OAuthBundle")
            .field("access_token", &R)
            .field("refresh_token", &self.refresh_token.as_ref().map(|_| R))
            .field("expires_at", &self.expires_at)
            .field("allowed_egress_hosts", &self.allowed_egress_hosts)
            .field("token_url", &self.token_url)
            .field("client_id", &self.client_id)
            .field("client_secret", &self.client_secret.as_ref().map(|_| R))
            .field("scopes", &self.scopes)
            .field("realm_id", &self.realm_id)
            .finish()
    }
}

impl Drop for OAuthBundle {
    fn drop(&mut self) {
        self.access_token.zeroize();
        if let Some(token) = &mut self.refresh_token {
            token.zeroize();
        }
        if let Some(secret) = &mut self.client_secret {
            secret.zeroize();
        }
    }
}

impl OAuthBundle {
    /// Check the bundle's own invariants: schema, non-empty access or refresh
    /// token, https token endpoint (loopback http in a debug build), and
    /// exact-host egress entries. Run on every bundle that is sealed or loaded,
    /// so a hand-written or tampered bundle cannot widen the allowlist.
    pub fn validate(&self) -> Result<()> {
        if self.schema != OAUTH_BUNDLE_SCHEMA {
            bail!(
                "oauth bundle schema {:?} is not {OAUTH_BUNDLE_SCHEMA:?}",
                self.schema
            );
        }
        if self.access_token.is_empty() && self.refresh_token.as_deref().is_none_or(str::is_empty) {
            bail!("an oauth bundle needs an access token or a refresh token");
        }
        if self.client_id.trim().is_empty() {
            bail!("an oauth bundle needs the OAuth client id it was issued to");
        }
        if ClientAuth::parse(&self.client_auth).is_none() {
            bail!("oauth bundle client_auth must be \"body\" or \"basic\"");
        }
        if self.allowed_egress_hosts.is_empty() {
            bail!("an oauth bundle needs at least one allowed egress host");
        }
        for host in &self.allowed_egress_hosts {
            validate_egress_host(host)
                .map_err(|reason| anyhow!("allowed egress host {host:?} {reason}"))?;
        }
        validate_endpoint_url(&self.token_url, "token_url")?;
        Ok(())
    }

    /// Parse a bundle from JSON text (for `--secret-file` import of a bundle
    /// obtained elsewhere) and validate it.
    pub fn from_json(text: &str) -> Result<Self> {
        let bundle: Self = serde_json::from_str(text)
            .map_err(|_| anyhow!("the oauth bundle is not valid JSON of the expected shape"))?;
        bundle.validate()?;
        Ok(bundle)
    }

    /// The `oauth` object stored next to the credential's `secret` in the
    /// sealed payload: everything but the access token, which is the `secret`.
    pub fn to_payload_object(&self) -> Value {
        serde_json::json!({
            "schema": self.schema,
            "refresh_token": self.refresh_token,
            "expires_at": self.expires_at,
            "allowed_egress_hosts": self.allowed_egress_hosts,
            "token_url": self.token_url,
            "client_id": self.client_id,
            "client_secret": self.client_secret,
            "client_auth": self.client_auth,
            "scopes": self.scopes,
            "realm_id": self.realm_id,
        })
    }

    /// Rebuild a bundle from a sealed payload's `secret` (the access token) and
    /// `oauth` object.
    pub fn from_payload(payload: &Value) -> Result<Self> {
        let access_token =
            payload.get("secret").and_then(Value::as_str).unwrap_or_default().to_string();
        let oauth = payload
            .get("oauth")
            .ok_or_else(|| anyhow!("the credential carries no oauth bundle"))?;
        let mut object = oauth.clone();
        object
            .as_object_mut()
            .ok_or_else(|| anyhow!("the oauth bundle is not an object"))?
            .insert("access_token".to_string(), Value::String(access_token));
        let bundle: Self = serde_json::from_value(object)
            .map_err(|_| anyhow!("the sealed oauth bundle is not of the expected shape"))?;
        bundle.validate()?;
        Ok(bundle)
    }
}

/// An authorization or token endpoint must be `https` (a debug build also
/// accepts a loopback `http` mock issuer, the same posture and reason as
/// `AH_CODEX_AUTH_ISSUER`: an environment that could redirect a shipped binary
/// to another issuer could phish the sign-in).
pub fn validate_endpoint_url(text: &str, what: &str) -> Result<url::Url> {
    let url = url::Url::parse(text).with_context(|| format!("{what} is not a URL"))?;
    if !url.username().is_empty() || url.password().is_some() {
        bail!("{what} must not carry userinfo");
    }
    let loopback = match url.host() {
        Some(url::Host::Domain(host)) => host == "localhost",
        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
        None => false,
    };
    match url.scheme() {
        "https" => Ok(url),
        "http" if loopback && cfg!(debug_assertions) => Ok(url),
        _ => bail!("{what} must be an https URL"),
    }
}

// ---------------------------------------------------------------------------

/// A token endpoint answer.
pub struct TokenAnswer {
    /// The access token.
    pub access_token: String,
    /// A refresh token, when issued.
    pub refresh_token: Option<String>,
    /// `expires_in`, seconds.
    pub expires_in: Option<u64>,
}

impl Drop for TokenAnswer {
    fn drop(&mut self) {
        self.access_token.zeroize();
        if let Some(token) = &mut self.refresh_token {
            token.zeroize();
        }
    }
}

/// Why a token request failed. Static causes: an issuer's error body is never
/// carried (it can echo request fields).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TokenRequestFailure {
    /// The issuer was unreachable, timed out, or sent an unreadable answer.
    Transport,
    /// The issuer refused the grant (`invalid_grant`, 400, 401, 403).
    Rejected,
    /// A success status with no usable token.
    Malformed,
    /// Device flow: the user has not finished yet.
    Pending,
    /// Device flow: poll slower.
    SlowDown,
}

/// The HTTP client every token-endpoint request uses: rustls, no redirects,
/// and a per-request timeout.
pub fn http_client() -> Result<reqwest::Client> {
    reqwest::Client::builder()
        .use_rustls_tls()
        // A redirect would carry the form body, and with it the grant, to
        // another host.
        .redirect(reqwest::redirect::Policy::none())
        .timeout(REQUEST_TIMEOUT)
        .build()
        .context("build the HTTP client")
}

/// Read a numeric `expires_in` (or `interval`) field, which some issuers send
/// as a string.
pub fn parse_expires_in(value: Option<&Value>) -> Option<u64> {
    match value? {
        Value::Number(n) => n.as_u64(),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
}

/// POST a form to a token endpoint and read the answer.
pub async fn token_request(
    token_url: &str,
    form: &[(&str, &str)],
    client_id: &str,
    client_secret: Option<&str>,
    auth: ClientAuth,
) -> Result<TokenAnswer, TokenRequestFailure> {
    let client = http_client().map_err(|_| TokenRequestFailure::Transport)?;
    let mut request = client.post(token_url).header("accept", "application/json");
    let mut fields: Vec<(&str, &str)> = form.to_vec();
    match (auth, client_secret) {
        (ClientAuth::Basic, Some(secret)) => {
            request = request.basic_auth(client_id, Some(secret));
        }
        (ClientAuth::Basic, None) | (ClientAuth::Body, None) => {
            fields.push(("client_id", client_id))
        }
        (ClientAuth::Body, Some(secret)) => {
            fields.push(("client_id", client_id));
            fields.push(("client_secret", secret));
        }
    }
    let response =
        request.form(&fields).send().await.map_err(|_| TokenRequestFailure::Transport)?;
    let status = response.status();
    let bytes = response.bytes().await.map_err(|_| TokenRequestFailure::Transport)?;
    let body: Option<Value> = serde_json::from_slice(&bytes).ok();
    if !status.is_success() {
        // RFC 8628 §3.5 / RFC 6749 §5.2 error codes steer the device poll loop.
        return Err(
            match body.as_ref().and_then(|b| b.get("error")).and_then(Value::as_str) {
                Some("authorization_pending") => TokenRequestFailure::Pending,
                Some("slow_down") => TokenRequestFailure::SlowDown,
                _ if status.is_server_error() => TokenRequestFailure::Transport,
                _ => TokenRequestFailure::Rejected,
            },
        );
    }
    let body = body.ok_or(TokenRequestFailure::Malformed)?;
    let access_token = body
        .get("access_token")
        .and_then(Value::as_str)
        .filter(|t| !t.is_empty())
        .ok_or(TokenRequestFailure::Malformed)?
        .to_string();
    Ok(TokenAnswer {
        access_token,
        refresh_token: body
            .get("refresh_token")
            .and_then(Value::as_str)
            .filter(|t| !t.is_empty())
            .map(str::to_string),
        expires_in: parse_expires_in(body.get("expires_in")),
    })
}

/// Exchange a refresh token for a new access token (RFC 6749 §6).
pub async fn refresh_access_token(
    token_url: &str,
    client_id: &str,
    client_secret: Option<&str>,
    auth: ClientAuth,
    refresh_token: &str,
) -> Result<TokenAnswer, TokenRequestFailure> {
    token_request(
        token_url,
        &[
            ("grant_type", "refresh_token"),
            ("refresh_token", refresh_token),
        ],
        client_id,
        client_secret,
        auth,
    )
    .await
}
