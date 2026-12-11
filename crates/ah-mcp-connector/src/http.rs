// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The HTTP client connector handlers call their SaaS API with.
//!
//! Three properties make it safe to put an egress broker in front of it
//! (`specs/Department-SaaS-Connectors.md` § The connector server; the broker
//! is milestone M7c):
//!
//! 1. **It goes where the environment says, and only there.** An `https`
//!    request goes through the proxy `HTTPS_PROXY` (or `https_proxy`) names,
//!    as an HTTP `CONNECT` tunnel, and `SSL_CERT_FILE` names a PEM bundle
//!    whose certificates are trusted *in addition to* the built-in public
//!    roots, so a broker that terminates TLS with a per-session CA is
//!    accepted. reqwest's own environment probing is switched off, so
//!    `NO_PROXY`, `ALL_PROXY` and `HTTP_PROXY` change nothing: a connector
//!    never decides on its own to bypass the proxy it was given. A bundle that
//!    cannot be read or holds no certificate is an error, not a silent
//!    fallback to the public roots.
//! 2. **It addresses one fixed origin.** A client is built for one
//!    [`ApiBase`], which a handler takes from a compile-time constant
//!    ([`ApiBase::production`] accepts only `&'static str` and only an
//!    `https` URL). A request path is joined under that base and refused if
//!    it would leave it. No argument, environment variable, manifest option
//!    or workspace file can change the origin; the one override,
//!    `ApiBase::test_override`, is compiled only into this crate's tests
//!    (the `test-hooks` feature).
//! 3. **It never follows a redirect.** A `3xx` is returned to the handler as
//!    a response: following it would carry the request's `Authorization` to
//!    whatever host the API names, which is the broker's redirect rule to
//!    judge (§ Destination lock rule 4), not the connector's.
//!
//! Credentials go in a header value in bearer form
//! (`RequestBuilder::bearer_auth`): the broker substitutes placeholders only
//! in header values, so an encoding such as HTTP Basic would hide a
//! placeholder from it (M7c Implementation Details).

use std::ffi::OsString;
use std::path::PathBuf;
use std::time::Duration;

use reqwest::{Method, RequestBuilder};
use serde_json::Value;
use url::Url;

/// Environment variables naming the HTTPS proxy, in the order they are read.
pub const HTTPS_PROXY_VARS: [&str; 2] = ["HTTPS_PROXY", "https_proxy"];

/// The environment variable naming an extra PEM CA bundle.
pub const EXTRA_CA_BUNDLE_VAR: &str = "SSL_CERT_FILE";

/// The default whole-request timeout.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(60);

/// The largest response body [`SaasHttpClient::send_json`] reads (32 MiB).
pub const MAX_RESPONSE_BYTES: usize = 32 * 1024 * 1024;

/// A configuration the client cannot be built from.
#[derive(Debug, thiserror::Error)]
pub enum HttpConfigError {
    /// `HTTPS_PROXY` is set to something that is not an `http`/`https` proxy URL.
    #[error("{var} is not a usable proxy URL: {reason}")]
    InvalidProxy {
        /// The variable read.
        var: &'static str,
        /// What is wrong.
        reason: String,
    },
    /// The extra CA bundle could not be read.
    #[error("cannot read the CA bundle {path}: {error}")]
    CaBundleUnreadable {
        /// The bundle's path.
        path: PathBuf,
        /// The I/O error.
        error: std::io::Error,
    },
    /// The extra CA bundle holds no usable certificate.
    #[error("the CA bundle {path} is not usable: {reason}")]
    CaBundleInvalid {
        /// The bundle's path.
        path: PathBuf,
        /// What is wrong.
        reason: String,
    },
    /// A connector's production base URL is not an `https` origin.
    #[error("invalid API base URL `{url}`: {reason}")]
    InvalidApiBase {
        /// The URL given.
        url: String,
        /// What is wrong.
        reason: String,
    },
    /// The HTTP client could not be constructed.
    #[error("cannot build the HTTP client: {0}")]
    Client(String),
}

/// A request that failed before a response was read in full.
#[derive(Debug, thiserror::Error)]
pub enum HttpError {
    /// The path would leave the connector's API base, or is malformed.
    #[error("refused request path `{path}`: {reason}")]
    InvalidPath {
        /// The path given.
        path: String,
        /// Why it is refused.
        reason: &'static str,
    },
    /// The request could not be sent or its response not read (connection,
    /// proxy, TLS verification, timeout).
    #[error("request failed: {0}")]
    Transport(String),
    /// The response body exceeded [`MAX_RESPONSE_BYTES`].
    #[error("response body exceeds {MAX_RESPONSE_BYTES} bytes")]
    ResponseTooLarge,
    /// The response body is not JSON.
    #[error("response (HTTP {status}) is not JSON")]
    NotJson {
        /// The response status.
        status: u16,
    },
}

/// The origin (and optional path prefix) a connector's API lives at.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ApiBase {
    url: Url,
    /// Only a test override may be plain `http` (a loopback mock).
    plain_http_allowed: bool,
}

impl ApiBase {
    /// A connector's production API base, such as `https://api.stripe.com`
    /// or `https://quickbooks.api.intuit.com/v3`.
    ///
    /// The `'static` lifetime is deliberate: the base is a constant in the
    /// handler's source, never a value read at run time. It must be `https`,
    /// name a host, and carry no userinfo, query or fragment.
    pub fn production(url: &'static str) -> Result<Self, HttpConfigError> {
        let invalid = |reason: &str| HttpConfigError::InvalidApiBase {
            url: url.to_string(),
            reason: reason.to_string(),
        };
        let parsed = Url::parse(url).map_err(|error| invalid(&error.to_string()))?;
        if parsed.scheme() != "https" {
            return Err(invalid("the scheme must be https"));
        }
        Self::checked(parsed, false).map_err(invalid)
    }

    /// TEST HOOK: an arbitrary base (a loopback fixture server, plain `http`
    /// allowed). Compiled only into this crate's tests and builds with the
    /// `test-hooks` feature, which no production build enables; nothing a
    /// workspace, a manifest or the process environment carries reaches it.
    #[cfg(any(test, feature = "test-hooks"))]
    pub fn test_override(url: Url) -> Self {
        Self {
            url,
            plain_http_allowed: true,
        }
    }

    fn checked(url: Url, plain_http_allowed: bool) -> Result<Self, &'static str> {
        if url.host_str().is_none_or(str::is_empty) {
            return Err("it must name a host");
        }
        if !url.username().is_empty() || url.password().is_some() {
            return Err("it must not carry userinfo");
        }
        if url.query().is_some() || url.fragment().is_some() {
            return Err("it must not carry a query or fragment");
        }
        Ok(Self {
            url,
            plain_http_allowed,
        })
    }

    /// The base URL.
    pub fn url(&self) -> &Url {
        &self.url
    }

    /// `path` (`/v1/balance`, optionally with `?query`) under this base.
    ///
    /// Refused: a path not starting with exactly one `/`, a backslash, a
    /// fragment, control characters, and any `.`/`..` segment (also
    /// percent-encoded), so a joined URL cannot climb out of the base's path
    /// prefix or name another authority. The joined URL is checked to keep
    /// the base's scheme, host and port.
    pub fn join(&self, path: &str) -> Result<Url, HttpError> {
        let refuse = |reason| HttpError::InvalidPath {
            path: path.to_string(),
            reason,
        };
        if !path.starts_with('/') || path.starts_with("//") {
            return Err(refuse("a path must start with a single `/`"));
        }
        if path.contains('\\') || path.contains('#') || path.chars().any(char::is_control) {
            return Err(refuse(
                "backslashes, fragments and control characters are not allowed",
            ));
        }
        let (path_part, query) = match path.split_once('?') {
            Some((path_part, query)) => (path_part, Some(query)),
            None => (path, None),
        };
        let dot_segment = path_part.split('/').any(|segment| {
            let decoded = segment.to_ascii_lowercase().replace("%2e", ".");
            decoded == "." || decoded == ".."
        });
        if dot_segment {
            return Err(refuse("`.` and `..` segments are not allowed"));
        }
        let prefix = self.url.path().trim_end_matches('/');
        let mut url = self.url.clone();
        url.set_path(&format!("{prefix}{path_part}"));
        url.set_query(query);
        let same_origin = url.scheme() == self.url.scheme()
            && url.host_str() == self.url.host_str()
            && url.port_or_known_default() == self.url.port_or_known_default();
        if !same_origin || !url.path().starts_with(prefix) {
            return Err(refuse("the path would leave the API base"));
        }
        Ok(url)
    }
}

/// How the client reaches the network: the proxy and the extra trust anchors.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HttpClientConfig {
    /// The proxy `https` requests are tunnelled through (`CONNECT`).
    pub https_proxy: Option<Url>,
    /// A PEM bundle of extra trusted CA certificates.
    pub extra_ca_bundle: Option<PathBuf>,
    /// The whole-request timeout.
    pub timeout: Duration,
}

impl Default for HttpClientConfig {
    fn default() -> Self {
        Self {
            https_proxy: None,
            extra_ca_bundle: None,
            timeout: DEFAULT_TIMEOUT,
        }
    }
}

impl HttpClientConfig {
    /// The configuration this process's environment gives
    /// ([`HTTPS_PROXY_VARS`], [`EXTRA_CA_BUNDLE_VAR`]).
    pub fn from_env() -> Result<Self, HttpConfigError> {
        Self::from_lookup(|name| std::env::var_os(name))
    }

    /// The configuration `lookup` gives, `lookup` standing for the
    /// environment. An empty variable counts as unset.
    pub fn from_lookup(lookup: impl Fn(&str) -> Option<OsString>) -> Result<Self, HttpConfigError> {
        let mut config = Self::default();
        for var in HTTPS_PROXY_VARS {
            let Some(value) = lookup(var).filter(|value| !value.is_empty()) else {
                continue;
            };
            config.https_proxy = Some(parse_proxy(var, value)?);
            break;
        }
        config.extra_ca_bundle =
            lookup(EXTRA_CA_BUNDLE_VAR).filter(|value| !value.is_empty()).map(PathBuf::from);
        Ok(config)
    }
}

/// A proxy URL as curl reads one: a bare `host:port` means `http://host:port`.
fn parse_proxy(var: &'static str, value: OsString) -> Result<Url, HttpConfigError> {
    let invalid = |reason: String| HttpConfigError::InvalidProxy { var, reason };
    let value = value.into_string().map_err(|_| invalid("it is not UTF-8".to_string()))?;
    let value = value.trim();
    let with_scheme = if value.contains("://") {
        value.to_string()
    } else {
        format!("http://{value}")
    };
    let url = Url::parse(&with_scheme).map_err(|error| invalid(error.to_string()))?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err(invalid(format!("unsupported scheme `{}`", url.scheme())));
    }
    if url.host_str().is_none_or(str::is_empty) {
        return Err(invalid("it names no host".to_string()));
    }
    Ok(url)
}

/// A response whose body was read and parsed as JSON.
#[derive(Clone, Debug, PartialEq)]
pub struct JsonResponse {
    /// The HTTP status (a `3xx` included: redirects are not followed).
    pub status: u16,
    /// The body (`null` for an empty body).
    pub body: Value,
}

/// An HTTP client bound to one connector's API base.
#[derive(Clone, Debug)]
pub struct SaasHttpClient {
    base: ApiBase,
    client: reqwest::Client,
}

impl SaasHttpClient {
    /// A client for `base`, reaching the network as `config` says.
    pub fn new(base: ApiBase, config: &HttpClientConfig) -> Result<Self, HttpConfigError> {
        let mut builder = reqwest::Client::builder()
            // No environment probing: the proxy is exactly `config`'s.
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .https_only(!base.plain_http_allowed)
            .timeout(config.timeout)
            .user_agent(concat!("ah-mcp-connector/", env!("CARGO_PKG_VERSION")));
        if let Some(proxy) = &config.https_proxy {
            let proxy = reqwest::Proxy::https(proxy.as_str())
                .map_err(|error| HttpConfigError::Client(error.to_string()))?;
            builder = builder.proxy(proxy);
        }
        if let Some(path) = &config.extra_ca_bundle {
            for certificate in read_ca_bundle(path)? {
                builder = builder.add_root_certificate(certificate);
            }
        }
        let client = builder.build().map_err(|error| HttpConfigError::Client(error.to_string()))?;
        Ok(Self { base, client })
    }

    /// The API base.
    pub fn base(&self) -> &ApiBase {
        &self.base
    }

    /// A request for `path` under the base (see [`ApiBase::join`]). The
    /// handler adds its headers (`bearer_auth`), query and body, then calls
    /// [`SaasHttpClient::send_json`] or sends it itself.
    pub fn request(&self, method: Method, path: &str) -> Result<RequestBuilder, HttpError> {
        Ok(self.client.request(method, self.base.join(path)?))
    }

    /// Send `request` and read its JSON body (at most [`MAX_RESPONSE_BYTES`]).
    /// Any status is a response; only a transport failure, an over-large body
    /// or a non-JSON body is an error.
    pub async fn send_json(&self, request: RequestBuilder) -> Result<JsonResponse, HttpError> {
        let mut response =
            request.send().await.map_err(|error| HttpError::Transport(describe(&error)))?;
        let status = response.status().as_u16();
        let mut body = Vec::new();
        while let Some(chunk) =
            response.chunk().await.map_err(|error| HttpError::Transport(describe(&error)))?
        {
            if body.len() + chunk.len() > MAX_RESPONSE_BYTES {
                return Err(HttpError::ResponseTooLarge);
            }
            body.extend_from_slice(&chunk);
        }
        let body = if body.iter().all(u8::is_ascii_whitespace) {
            Value::Null
        } else {
            serde_json::from_slice(&body).map_err(|_| HttpError::NotJson { status })?
        };
        Ok(JsonResponse { status, body })
    }
}

/// A reqwest error with its whole cause chain (the TLS or proxy reason is
/// usually a few levels down), so a handler's tool error says why.
fn describe(error: &reqwest::Error) -> String {
    let mut text = error.to_string();
    let mut source = std::error::Error::source(error);
    while let Some(cause) = source {
        text.push_str(": ");
        text.push_str(&cause.to_string());
        source = cause.source();
    }
    text
}

fn read_ca_bundle(path: &PathBuf) -> Result<Vec<reqwest::Certificate>, HttpConfigError> {
    let pem = std::fs::read(path).map_err(|error| HttpConfigError::CaBundleUnreadable {
        path: path.clone(),
        error,
    })?;
    let certificates = reqwest::Certificate::from_pem_bundle(&pem).map_err(|error| {
        HttpConfigError::CaBundleInvalid {
            path: path.clone(),
            reason: error.to_string(),
        }
    })?;
    if certificates.is_empty() {
        return Err(HttpConfigError::CaBundleInvalid {
            path: path.clone(),
            reason: "it holds no PEM certificate".to_string(),
        });
    }
    Ok(certificates)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<OsString> {
        let pairs: Vec<(String, String)> =
            pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        move |name| pairs.iter().find(|(k, _)| k == name).map(|(_, v)| OsString::from(v))
    }

    #[test]
    fn production_bases_must_be_https_origins() {
        assert!(ApiBase::production("https://api.stripe.com").is_ok());
        assert!(ApiBase::production("https://quickbooks.api.intuit.com/v3").is_ok());
        for bad in [
            "http://api.stripe.com",
            "https://user:pw@api.stripe.com",
            "https://api.stripe.com/?x=1",
            "https://api.stripe.com/#f",
            "file:///etc/passwd",
            "not a url",
        ] {
            assert!(ApiBase::production(bad).is_err(), "{bad} must be refused");
        }
    }

    /// Any userinfo is refused, a user name or a password alone included: a
    /// production base names a host and nothing to authenticate with.
    #[test]
    fn a_production_base_with_a_user_name_or_a_password_alone_is_refused() {
        for bad in [
            "https://user@api.stripe.com",
            "https://:secret@api.stripe.com",
        ] {
            assert!(ApiBase::production(bad).is_err(), "{bad} must be refused");
        }
    }

    #[test]
    fn joined_paths_stay_under_the_base() {
        let base = ApiBase::production("https://api.example.com/v3").unwrap();
        assert_eq!(
            base.join("/company/1/query?minorversion=70").unwrap().as_str(),
            "https://api.example.com/v3/company/1/query?minorversion=70"
        );
        for bad in [
            "v1/x",
            "//evil.example/x",
            "/../x",
            "/a/%2e%2E/x",
            "/a/./x",
            "/a\\b",
            "/a#frag",
            "/a\nb",
            "https://evil.example/x",
        ] {
            assert!(
                matches!(base.join(bad), Err(HttpError::InvalidPath { .. })),
                "{bad:?} must be refused"
            );
        }
        let root = ApiBase::production("https://api.example.com").unwrap();
        assert_eq!(
            root.join("/v1/balance").unwrap().as_str(),
            "https://api.example.com/v1/balance"
        );
        // An `@` in the path is a path character, not userinfo.
        assert_eq!(
            root.join("/a@evil.example").unwrap().host_str(),
            Some("api.example.com")
        );
    }

    #[test]
    fn the_proxy_and_ca_bundle_come_from_the_environment() {
        let config =
            HttpClientConfig::from_lookup(env(&[("HTTPS_PROXY", "127.0.0.1:3128")])).unwrap();
        assert_eq!(
            config.https_proxy.unwrap().as_str(),
            "http://127.0.0.1:3128/"
        );
        let config = HttpClientConfig::from_lookup(env(&[
            ("HTTPS_PROXY", ""),
            ("https_proxy", "http://proxy.local:8080"),
            ("SSL_CERT_FILE", "/tmp/ca.pem"),
        ]))
        .unwrap();
        assert_eq!(config.https_proxy.unwrap().host_str(), Some("proxy.local"));
        assert_eq!(config.extra_ca_bundle, Some(PathBuf::from("/tmp/ca.pem")));
        // Variables other than the two read here change nothing.
        let config = HttpClientConfig::from_lookup(env(&[
            ("HTTP_PROXY", "http://other:1"),
            ("ALL_PROXY", "http://other:2"),
            ("NO_PROXY", "*"),
        ]))
        .unwrap();
        assert_eq!(config, HttpClientConfig::default());
        for bad in ["socks5://127.0.0.1:1080", "http://", "ftp://proxy:21"] {
            assert!(
                HttpClientConfig::from_lookup(env(&[("HTTPS_PROXY", bad)])).is_err(),
                "{bad} must be refused"
            );
        }
    }

    #[test]
    fn an_unreadable_or_empty_ca_bundle_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let missing = HttpClientConfig {
            extra_ca_bundle: Some(dir.path().join("missing.pem")),
            ..HttpClientConfig::default()
        };
        let base = ApiBase::production("https://api.example.com").unwrap();
        assert!(matches!(
            SaasHttpClient::new(base.clone(), &missing),
            Err(HttpConfigError::CaBundleUnreadable { .. })
        ));
        let empty = dir.path().join("empty.pem");
        std::fs::write(&empty, "not a certificate\n").unwrap();
        let empty = HttpClientConfig {
            extra_ca_bundle: Some(empty),
            ..HttpClientConfig::default()
        };
        assert!(matches!(
            SaasHttpClient::new(base, &empty),
            Err(HttpConfigError::CaBundleInvalid { .. })
        ));
    }
}
