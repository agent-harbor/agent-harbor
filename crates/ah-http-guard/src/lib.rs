// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Host and Origin guards for Agent Harbor's HTTP listeners
//! (specs/REST-Service/API.md §"Security and Tenancy", **Host** and
//! **Origin**).
//!
//! A web page the user opens can reach a listener on this machine in two
//! ways a server must refuse:
//!
//! - **DNS rebinding.** The page's own name is re-resolved to this machine,
//!   so the browser treats the server as the page's origin and lets it read
//!   every answer. Its requests still name the page's host, so a listener
//!   that answers only hosts naming it refuses them ([`HostAllowList`],
//!   `421 Misdirected Request`,
//!   <https://www.rfc-editor.org/rfc/rfc9110#name-421-misdirected-request>).
//! - **Cross-site requests.** Without any rebinding, a page may send
//!   requests the browser does not preflight (a `text/plain` POST, a
//!   top-level navigation) and open WebSockets to any host; the server acts
//!   on them though the page cannot read the answer. A browser marks them:
//!   `Origin` (<https://www.rfc-editor.org/rfc/rfc6454#section-7>) and
//!   `Sec-Fetch-Site` (<https://www.w3.org/TR/fetch-metadata/>). A request
//!   that changes state, upgrades to a WebSocket, streams, or is one of the
//!   listed side-effecting GETs is refused when it comes from another origin
//!   ([`OriginPolicy`], `403 Forbidden`).
//!
//! A request with neither header is not a browser's (a CLI, an SDK, a
//! server) and is not refused by the Origin check; one that names no host
//! at all is not refused by the Host check.
//!
//! [`GuardLayer`] applies both as a tower layer over `http` 1.x requests,
//! generic over the response body, so every listener uses this one
//! implementation whatever its axum version.

use std::future::Future;
use std::net::IpAddr;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

use http::header::{self, HeaderName, HeaderValue};
use http::{HeaderMap, Method, Request, Response, StatusCode, Uri};

/// The names, besides IP literals and `localhost`, a server answers to:
/// comma-separated, case-insensitive.
pub const ALLOWED_HOSTS_ENV: &str = "AH_DAEMON_ALLOWED_HOSTS";

/// The origins, besides a request host's own, whose browser requests a
/// server accepts: comma-separated `scheme://host[:port]`.
pub const ALLOWED_ORIGINS_ENV: &str = "AH_DAEMON_ALLOWED_ORIGINS";

/// The host part of a `Host` header value or request authority
/// (`[::1]:8080` → `::1`), lowercase; `None` for anything that is not a bare
/// authority.
pub fn host_name(authority: &str) -> Option<String> {
    let authority = authority.trim();
    if authority.is_empty()
        || authority
            .bytes()
            .any(|b| matches!(b, b'@' | b'/' | b'?' | b'#' | b'\\') || b.is_ascii_whitespace())
    {
        return None;
    }
    let url = url::Url::parse(&format!("http://{authority}/")).ok()?;
    let host = url.host_str()?.trim_start_matches('[').trim_end_matches(']');
    Some(host.to_ascii_lowercase())
}

/// The comma-separated values of environment variable `var`, trimmed, the
/// empty ones dropped.
fn env_list(var: &str) -> Vec<String> {
    std::env::var(var)
        .unwrap_or_default()
        .split(',')
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
        .collect()
}

/// Why a request was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    /// It names a host this server does not answer to (`421`).
    Host,
    /// A browser sent it from another origin (`403`).
    Origin,
}

impl Refusal {
    /// The status this refusal answers with.
    pub fn status(self) -> StatusCode {
        match self {
            Self::Host => StatusCode::MISDIRECTED_REQUEST,
            Self::Origin => StatusCode::FORBIDDEN,
        }
    }

    /// A problem body (RFC 9457) naming what a deployment configures, never
    /// echoing the request's host or origin.
    pub fn problem(self) -> String {
        let (kind, title, detail) = match self {
            Self::Host => (
                "misdirected-request",
                "Misdirected Request",
                format!(
                    "this server does not answer to the host the request names; a deployment \
                     reached under another name lists it in {ALLOWED_HOSTS_ENV} or configures it \
                     as its public base URL"
                ),
            ),
            Self::Origin => (
                "cross-origin-request",
                "Forbidden",
                format!(
                    "this server refuses this request from a browser page of another origin; a \
                     deployment whose web interface is served from another origin lists it in \
                     {ALLOWED_ORIGINS_ENV}"
                ),
            ),
        };
        serde_json::json!({
            "type": format!("https://docs.agent-harbor.dev/errors/{kind}"),
            "title": title,
            "status": self.status().as_u16(),
            "detail": detail,
        })
        .to_string()
    }
}

// ---------------------------------------------------------------------------
// Host
// ---------------------------------------------------------------------------

/// The hosts one listener answers to.
///
/// Always: IP literals (DNS rebinding needs a name, and a page served under
/// an IP literal is of that origin) and exactly `localhost`, which browsers
/// resolve to loopback themselves
/// (<https://www.rfc-editor.org/rfc/rfc6761#section-6.3>). A name under
/// `.localhost` is not answered unless listed: not every browser or resolver
/// keeps those off DNS. Besides: the names given to [`Self::with_names`],
/// and this machine's own host name on a request that arrived over the
/// listener's own TLS ([`Self::with_own_host_name_over_tls`]): over plain
/// HTTP a search domain or an outside resolver could give that name to a
/// page.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HostAllowList {
    names: Vec<String>,
    own_over_tls: Option<(String, HeaderName)>,
}

impl HostAllowList {
    /// IP literals and `localhost` only.
    pub fn new() -> Self {
        Self::default()
    }

    /// Also answer `names` (bare names or authorities; values that are not
    /// are ignored).
    pub fn with_names<I, S>(mut self, names: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        self.names.extend(names.into_iter().filter_map(|name| host_name(name.as_ref())));
        self
    }

    /// Also answer the names in environment variable `var` (comma-separated).
    pub fn with_names_from_env(self, var: &str) -> Self {
        self.with_names(env_list(var))
    }

    /// Also answer `own` (this machine's host name) on a request that
    /// carries `tls_marker`, the header the listener's own TLS acceptor sets
    /// (and its plain listeners strip).
    pub fn with_own_host_name_over_tls(
        mut self,
        own: Option<&str>,
        tls_marker: HeaderName,
    ) -> Self {
        self.own_over_tls = own.and_then(host_name).map(|own| (own, tls_marker));
        self
    }

    /// Whether `authority` names this listener; `over_tls` is whether the
    /// request arrived over its own TLS.
    pub fn allows(&self, authority: &str, over_tls: bool) -> bool {
        let Some(host) = host_name(authority) else {
            return false;
        };
        host.parse::<IpAddr>().is_ok()
            || host == "localhost"
            || self.names.contains(&host)
            || (over_tls && self.own_over_tls.as_ref().is_some_and(|(own, _)| *own == host))
    }

    /// Check a request's host: its `Host` header, else its target's
    /// authority (HTTP/2). A request that names none passes; an empty or
    /// non-text `Host` is refused.
    pub fn check(&self, headers: &HeaderMap, uri: &Uri) -> Result<(), Refusal> {
        let host = match headers.get(header::HOST) {
            Some(value) => value.to_str().map_err(|_| Refusal::Host)?,
            None => match uri.authority() {
                Some(authority) => authority.as_str(),
                None => return Ok(()),
            },
        };
        let over_tls = self
            .own_over_tls
            .as_ref()
            .is_some_and(|(_, marker)| headers.contains_key(marker));
        if self.allows(host, over_tls) {
            Ok(())
        } else {
            Err(Refusal::Host)
        }
    }
}

// ---------------------------------------------------------------------------
// Origin
// ---------------------------------------------------------------------------

/// A path pattern: `/`-separated segments, `*` matching any one segment
/// (`/api/v1/sessions/*/stop`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PathPattern(Vec<String>);

impl PathPattern {
    /// The pattern `pattern`.
    pub fn new(pattern: &str) -> Self {
        Self(pattern.trim_matches('/').split('/').map(str::to_string).collect())
    }

    /// Whether `path` (a request path, without its query) matches.
    pub fn matches(&self, path: &str) -> bool {
        let segments: Vec<&str> = path.trim_matches('/').split('/').collect();
        segments.len() == self.0.len()
            && self.0.iter().zip(&segments).all(|(want, got)| want == "*" || want == got)
    }
}

/// A GET with a side effect: its path, and the query key whose presence
/// makes it one (`None`: every request to the path).
#[derive(Debug, Clone, PartialEq, Eq)]
struct SideEffectingGet {
    path: PathPattern,
    query_key: Option<String>,
}

/// The browser requests one listener accepts from another origin: none,
/// except from the origins it lists.
///
/// A request is checked when it changes state (any method but GET, HEAD and
/// OPTIONS), upgrades to a WebSocket, asks for an event stream, or is a
/// listed side-effecting GET. A checked request is refused when its
/// `Origin` is not the request host's own origin (over `http` or `https`)
/// or a listed one (`Origin: null`, from a sandboxed frame or a `file:` or
/// `data:` page, never is), or, sent without `Origin`, when its
/// `Sec-Fetch-Site` is `cross-site` or `same-site` (a top-level cross-site
/// navigation sends no `Origin`). A request with neither header is not a
/// browser's and passes, as does one to an exempt path (a route that
/// authenticates a cross-site caller itself).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OriginPolicy {
    origins: Vec<String>,
    loopback_origins: bool,
    exempt: Vec<PathPattern>,
    side_effecting_gets: Vec<SideEffectingGet>,
}

/// `origin` as `scheme://host[:port]`, lowercase, with the scheme's default
/// port dropped; `None` for `null` and anything that is not an origin.
fn normalize_origin(origin: &str) -> Option<String> {
    let origin = origin.trim();
    if origin.eq_ignore_ascii_case("null") {
        return None;
    }
    let url = url::Url::parse(origin).ok()?;
    if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none() {
        return None;
    }
    // `Url::origin` drops a default port and lowercases the host.
    let serialized = url.origin().ascii_serialization();
    (serialized != "null").then_some(serialized)
}

impl OriginPolicy {
    /// No other origin accepted.
    pub fn new() -> Self {
        Self::default()
    }

    /// Also accept `origins` (`scheme://host[:port]`; values that are not
    /// origins are ignored).
    pub fn with_origins<I, S>(mut self, origins: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        self.origins
            .extend(origins.into_iter().filter_map(|origin| normalize_origin(origin.as_ref())));
        self
    }

    /// Also accept the origins in environment variable `var`
    /// (comma-separated).
    pub fn with_origins_from_env(self, var: &str) -> Self {
        self.with_origins(env_list(var))
    }

    /// Also accept any loopback origin (`http://localhost:*`,
    /// `http://127.0.0.1:*`, `http://[::1]:*`): a development and test
    /// server's switch, whose pages are served by processes on this machine.
    pub fn accepting_loopback_origins(mut self, accept: bool) -> Self {
        self.loopback_origins = accept;
        self
    }

    /// Never check requests to `pattern` (`*` matches one segment): a route
    /// that authenticates a cross-site caller itself.
    pub fn exempting(mut self, pattern: &str) -> Self {
        self.exempt.push(PathPattern::new(pattern));
        self
    }

    /// Check GETs to `pattern` (with `query_key` present, when given) as
    /// requests that change state.
    pub fn with_side_effecting_get(mut self, pattern: &str, query_key: Option<&str>) -> Self {
        self.side_effecting_gets.push(SideEffectingGet {
            path: PathPattern::new(pattern),
            query_key: query_key.map(str::to_string),
        });
        self
    }

    fn is_checked(&self, method: &Method, uri: &Uri, headers: &HeaderMap) -> bool {
        if !matches!(*method, Method::GET | Method::HEAD | Method::OPTIONS) {
            return true;
        }
        let upgrade = headers
            .get(header::UPGRADE)
            .and_then(|value| value.to_str().ok())
            .is_some_and(|value| value.eq_ignore_ascii_case("websocket"));
        let stream = headers
            .get_all(header::ACCEPT)
            .iter()
            .filter_map(|value| value.to_str().ok())
            .any(|value| value.to_ascii_lowercase().contains("text/event-stream"));
        upgrade
            || stream
            || self.side_effecting_gets.iter().any(|get| {
                get.path.matches(uri.path())
                    && get.query_key.as_deref().is_none_or(|key| {
                        // Decoded as the handlers' query extractors decode it
                        // (application/x-www-form-urlencoded), so no spelling
                        // of the key the handler reads escapes the check.
                        uri.query().is_some_and(|query| {
                            url::form_urlencoded::parse(query.as_bytes())
                                .any(|(name, _)| name == key)
                        })
                    })
            })
    }

    /// Whether `origin` is one this policy accepts from another origin (a
    /// listed origin, or a loopback one when those are accepted): what a
    /// CORS layer may answer a preflight from, so the browser's view and
    /// this check agree.
    pub fn accepts_listed(&self, origin: &str) -> bool {
        self.accepts(origin, None)
    }

    /// Whether `origin` is the request host's own origin or an accepted one.
    fn accepts(&self, origin: &str, host: Option<&str>) -> bool {
        let Some(origin) = normalize_origin(origin) else {
            return false;
        };
        let own = host.is_some_and(|host| {
            ["http", "https"].iter().any(|scheme| {
                normalize_origin(&format!("{scheme}://{host}")).as_deref() == Some(origin.as_str())
            })
        });
        let loopback = self.loopback_origins
            && url::Url::parse(&origin).ok().is_some_and(|url| {
                url.scheme() == "http"
                    && url.host_str().is_some_and(|host| {
                        host == "localhost"
                            || host
                                .trim_start_matches('[')
                                .trim_end_matches(']')
                                .parse::<IpAddr>()
                                .is_ok_and(|ip| ip.is_loopback())
                    })
            });
        own || loopback || self.origins.contains(&origin)
    }

    /// Check a request (type docs).
    pub fn check(&self, method: &Method, uri: &Uri, headers: &HeaderMap) -> Result<(), Refusal> {
        if !self.is_checked(method, uri, headers)
            || self.exempt.iter().any(|pattern| pattern.matches(uri.path()))
        {
            return Ok(());
        }
        let host = headers
            .get(header::HOST)
            .and_then(|value| value.to_str().ok())
            .or_else(|| uri.authority().map(|authority| authority.as_str()));
        match headers.get(header::ORIGIN).map(HeaderValue::to_str) {
            Some(Ok(origin)) if self.accepts(origin, host) => Ok(()),
            Some(_) => Err(Refusal::Origin),
            None => match headers
                .get("sec-fetch-site")
                .and_then(|value| value.to_str().ok())
                .map(str::to_ascii_lowercase)
                .as_deref()
            {
                Some("cross-site" | "same-site") => Err(Refusal::Origin),
                _ => Ok(()),
            },
        }
    }
}

// ---------------------------------------------------------------------------
// The layer
// ---------------------------------------------------------------------------

/// A tower layer applying a [`HostAllowList`] (first) and an
/// [`OriginPolicy`] to every request, before the inner service sees it.
#[derive(Debug, Clone, Default)]
pub struct GuardLayer {
    host: Option<Arc<HostAllowList>>,
    origin: Option<Arc<OriginPolicy>>,
}

impl GuardLayer {
    /// A layer checking `host` (when given) and `origin` (when given).
    pub fn new(host: Option<HostAllowList>, origin: Option<OriginPolicy>) -> Self {
        Self {
            host: host.map(Arc::new),
            origin: origin.map(Arc::new),
        }
    }

    /// Check a request's parts with this layer's guards.
    pub fn check(&self, method: &Method, uri: &Uri, headers: &HeaderMap) -> Result<(), Refusal> {
        if let Some(host) = &self.host {
            host.check(headers, uri)?;
        }
        if let Some(origin) = &self.origin {
            origin.check(method, uri, headers)?;
        }
        Ok(())
    }
}

impl<S> tower::Layer<S> for GuardLayer {
    type Service = Guard<S>;

    fn layer(&self, inner: S) -> Self::Service {
        Guard {
            inner,
            layer: self.clone(),
        }
    }
}

/// The service [`GuardLayer`] wraps around a listener's application.
#[derive(Debug, Clone)]
pub struct Guard<S> {
    inner: S,
    layer: GuardLayer,
}

impl<S, ReqBody, ResBody> tower::Service<Request<ReqBody>> for Guard<S>
where
    S: tower::Service<Request<ReqBody>, Response = Response<ResBody>>,
    S::Future: Send + 'static,
    ResBody: From<String> + Send + 'static,
{
    type Response = Response<ResBody>;
    type Error = S::Error;
    type Future = Pin<Box<dyn Future<Output = Result<Self::Response, Self::Error>> + Send>>;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        self.inner.poll_ready(cx)
    }

    fn call(&mut self, request: Request<ReqBody>) -> Self::Future {
        match self.layer.check(request.method(), request.uri(), request.headers()) {
            Ok(()) => Box::pin(self.inner.call(request)),
            Err(refusal) => {
                tracing::warn!(
                    refusal = ?refusal,
                    method = %request.method(),
                    path = %request.uri().path(),
                    "refused a request a browser page could have sent from elsewhere"
                );
                let mut response = Response::new(ResBody::from(refusal.problem()));
                *response.status_mut() = refusal.status();
                response.headers_mut().insert(
                    header::CONTENT_TYPE,
                    HeaderValue::from_static("application/problem+json"),
                );
                Box::pin(async move { Ok(response) })
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(method: Method, uri: &str, headers: &[(&str, &str)]) -> (Method, Uri, HeaderMap) {
        let mut map = HeaderMap::new();
        for (name, value) in headers {
            map.append(
                HeaderName::from_bytes(name.as_bytes()).unwrap(),
                HeaderValue::from_str(value).unwrap(),
            );
        }
        (method, uri.parse().unwrap(), map)
    }

    #[test]
    fn host_names_are_parsed_strictly() {
        assert_eq!(host_name("127.0.0.1:8080").as_deref(), Some("127.0.0.1"));
        assert_eq!(host_name("[::1]:8080").as_deref(), Some("::1"));
        assert_eq!(
            host_name("Daemon.Example.Lan").as_deref(),
            Some("daemon.example.lan")
        );
        for bad in ["", "a b", "x@127.0.0.1", "127.0.0.1/x", "h?x", "h#x"] {
            assert_eq!(host_name(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn only_exactly_localhost_and_the_own_name_over_tls_are_answered() {
        let marker = HeaderName::from_static("x-test-tls");
        let list = HostAllowList::new()
            .with_names(["hub.example.lan"])
            .with_own_host_name_over_tls(Some("box"), marker.clone());
        for ok in [
            "127.0.0.1:1",
            "[::1]",
            "localhost",
            "LOCALHOST:3001",
            "hub.example.lan:443",
        ] {
            assert!(list.allows(ok, false), "{ok}");
        }
        for refused in [
            "daemon.localhost",
            "a.localhost:3001",
            "box",
            "attacker.example",
        ] {
            assert!(!list.allows(refused, false), "{refused}");
        }
        assert!(list.allows("box:443", true), "the own name over TLS");
        let (_, uri, mut headers) = request(Method::GET, "/", &[("host", "box")]);
        assert_eq!(list.check(&headers, &uri), Err(Refusal::Host));
        headers.insert(marker, HeaderValue::from_static("1"));
        assert_eq!(list.check(&headers, &uri), Ok(()));
    }

    #[test]
    fn a_checked_browser_request_from_another_origin_is_refused() {
        let policy = OriginPolicy::new()
            .with_origins(["http://localhost:3000"])
            .with_side_effecting_get("/api/v1/areqs", Some("refresh"))
            .exempting("/api/v1/notifications/*/remote-view/ws");
        let check = |method, uri, headers: &[(&str, &str)]| {
            let (m, u, h) = request(method, uri, headers);
            policy.check(&m, &u, &h)
        };
        let host = ("host", "127.0.0.1:3001");
        // Refused.
        for (method, uri, headers) in [
            (
                Method::POST,
                "/api/v1/tasks",
                vec![host, ("origin", "https://attacker.example")],
            ),
            (
                Method::POST,
                "/api/v1/tasks",
                vec![host, ("origin", "null")],
            ),
            (
                Method::POST,
                "/api/v1/tasks",
                vec![host, ("sec-fetch-site", "cross-site")],
            ),
            (
                Method::POST,
                "/api/v1/tasks",
                vec![host, ("sec-fetch-site", "same-site")],
            ),
            (
                Method::GET,
                "/api/v1/sessions/x/terminal",
                vec![host, ("upgrade", "websocket"), ("origin", "null")],
            ),
            (
                Method::GET,
                "/api/v1/sessions/x/events",
                vec![
                    host,
                    ("accept", "text/event-stream"),
                    ("origin", "https://attacker.example"),
                ],
            ),
            (
                Method::GET,
                "/api/v1/areqs?refresh=true",
                vec![host, ("sec-fetch-site", "cross-site")],
            ),
            // The key in any spelling the handler's query extractor decodes.
            (
                Method::GET,
                "/api/v1/areqs?re%66resh=true",
                vec![host, ("sec-fetch-site", "cross-site")],
            ),
            (
                Method::GET,
                "/api/v1/areqs?limit=5&%72efresh",
                vec![host, ("sec-fetch-site", "cross-site")],
            ),
            (
                Method::POST,
                "/api/v1/tasks",
                vec![host, ("origin", "http://127.0.0.1:3002")],
            ),
        ] {
            assert_eq!(
                check(method.clone(), uri, &headers),
                Err(Refusal::Origin),
                "{method} {uri} {headers:?}"
            );
        }
        // Accepted.
        for (method, uri, headers) in [
            (Method::POST, "/api/v1/tasks", vec![host]),
            (
                Method::POST,
                "/api/v1/tasks",
                vec![host, ("origin", "http://127.0.0.1:3001")],
            ),
            (
                Method::POST,
                "/api/v1/tasks",
                vec![host, ("origin", "https://127.0.0.1:3001")],
            ),
            (
                Method::POST,
                "/api/v1/tasks",
                vec![host, ("sec-fetch-site", "same-origin")],
            ),
            (
                Method::POST,
                "/api/v1/tasks",
                vec![host, ("origin", "http://localhost:3000")],
            ),
            (
                Method::GET,
                "/api/v1/sessions",
                vec![host, ("origin", "https://attacker.example")],
            ),
            (
                Method::GET,
                "/api/v1/areqs",
                vec![host, ("sec-fetch-site", "cross-site")],
            ),
            (
                Method::GET,
                "/api/v1/sessions/x/events",
                vec![
                    host,
                    ("accept", "text/event-stream"),
                    ("sec-fetch-site", "same-origin"),
                ],
            ),
            (
                Method::GET,
                "/api/v1/notifications/n/remote-view/ws",
                vec![host, ("upgrade", "websocket"), ("origin", "null")],
            ),
        ] {
            assert_eq!(
                check(method.clone(), uri, &headers),
                Ok(()),
                "{method} {uri} {headers:?}"
            );
        }
        let loopback = OriginPolicy::new().accepting_loopback_origins(true);
        let (m, u, h) = request(
            Method::POST,
            "/x",
            &[host, ("origin", "http://127.0.0.1:3002")],
        );
        assert_eq!(loopback.check(&m, &u, &h), Ok(()));
        let (m, u, h) = request(
            Method::POST,
            "/x",
            &[host, ("origin", "http://attacker.example")],
        );
        assert_eq!(loopback.check(&m, &u, &h), Err(Refusal::Origin));
    }

    #[tokio::test]
    async fn the_layer_answers_a_refusal_and_passes_the_rest() {
        use tower::{Layer, Service};
        let layer = GuardLayer::new(Some(HostAllowList::new()), Some(OriginPolicy::new()));
        let mut service = layer.layer(tower::service_fn(|_request: Request<String>| async {
            Ok::<_, std::convert::Infallible>(Response::new(String::from("inner")))
        }));
        let call = |host: &str, origin: Option<&str>| {
            let mut builder =
                Request::builder().method(Method::POST).uri("/x").header("host", host);
            if let Some(origin) = origin {
                builder = builder.header("origin", origin);
            }
            builder.body(String::new()).unwrap()
        };
        let response = service.call(call("attacker.example", None)).await.unwrap();
        assert_eq!(response.status(), StatusCode::MISDIRECTED_REQUEST);
        assert!(
            !response.body().contains("attacker.example"),
            "the host is not echoed"
        );
        let response =
            service.call(call("127.0.0.1", Some("https://attacker.example"))).await.unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        let response = service.call(call("127.0.0.1", None)).await.unwrap();
        assert_eq!(response.body(), "inner");
    }
}
