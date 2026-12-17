// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The host a request names must be one this server answers to
//! (specs/REST-Service/API.md §"Security and Tenancy", **Host**).
//!
//! Every listener of a single-user server runs [`host_guard`] before
//! anything else: the REST listener and its TLS listener, the daemon's
//! token-only session listener (all serve [`crate::server::Server`]'s
//! application) and the ACP WebSocket gateway ([`crate::acp::gateway`]). A
//! host is answered when it is an IP literal, `localhost` or a name under
//! `.localhost`, this machine's host name, the host of the configured public
//! base URL or canonical origin, one of the hosted front door's
//! origin-ingress hosts, a name in [`TLS_SANS_ENV`] (the names the server's
//! certificate covers) or a name listed in [`ALLOWED_HOSTS_ENV`]; any other
//! is refused with `421 Misdirected Request`
//! (<https://www.rfc-editor.org/rfc/rfc9110#name-421-misdirected-request>).
//!
//! A multi-tenant deployment authenticates every request and its front door
//! owns its host policy, so a rebinding page, which carries no credential of
//! the deployment's, gains nothing there; the guard applies to single-user
//! servers, where a request without a credential acts as the owner.
//!
//! The threat is DNS rebinding: a page a browser loaded from a name the
//! attacker controls, re-resolved to this machine, is same-origin with the
//! server as far as the browser knows and may read every answer. Its requests
//! still name the attacker's host, so refusing a host the server does not
//! answer to refuses them, whatever the route and whatever credential is
//! configured. IP literals are always answered: rebinding needs a name, and a
//! page served under an IP literal is of that origin.
//! (<https://en.wikipedia.org/wiki/DNS_rebinding>)
//!
//! A request that names no host at all (no `Host` header and no authority in
//! its target) is not a browser's: every browser sends `Host` under
//! HTTP/1.1 and the `:authority` under HTTP/2. It is let through, so the
//! in-process callers that build requests without one keep working.

use std::net::IpAddr;
use std::sync::Arc;

use axum::extract::{Request, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};

use crate::config::ServerConfig;

/// The names, besides IP literals and `localhost`, a server answers to:
/// comma-separated, case-insensitive.
pub const ALLOWED_HOSTS_ENV: &str = "AH_DAEMON_ALLOWED_HOSTS";

/// The names and addresses a hub's certificate covers (comma-separated), as
/// the hub's first start reads them; a server answers the names among them.
pub const TLS_SANS_ENV: &str = "AH_TLS_SANS";

/// The host part of a `Host` header value or request authority
/// (`[::1]:8080` → `::1`), lowercase; `None` for anything that is not a bare
/// authority.
pub(crate) fn host_name(authority: &str) -> Option<String> {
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

/// The hosts one server answers to, read once from its configuration and
/// [`ALLOWED_HOSTS_ENV`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HostAllowList {
    /// Configured names, lowercase.
    names: Vec<String>,
}

impl HostAllowList {
    /// The configured public base URL's and canonical origin's hosts, the
    /// hosted front door's origin-ingress hosts, the names in
    /// [`ALLOWED_HOSTS_ENV`] and [`TLS_SANS_ENV`], and this machine's host
    /// name.
    pub fn from_config(config: &ServerConfig) -> Self {
        let configured = [
            config.public_base_url.as_deref(),
            config.platform.canonical_origin.as_deref(),
        ]
        .into_iter()
        .flatten()
        .filter_map(|base| url::Url::parse(base).ok())
        .filter_map(|url| url.host_str().map(str::to_ascii_lowercase));
        // The hosted front door's origin-ingress hosts: the edge forwards
        // requests to this server under them.
        let ingress = config
            .platform
            .front_door_origin_hosts
            .iter()
            .filter_map(|host| host_name(host));
        let listed = [ALLOWED_HOSTS_ENV, TLS_SANS_ENV]
            .into_iter()
            .flat_map(|var| {
                std::env::var(var)
                    .unwrap_or_default()
                    .split(',')
                    .filter_map(host_name)
                    .collect::<Vec<_>>()
            })
            .collect::<Vec<_>>();
        // This machine's own name, which the internal CA puts in the hub's
        // certificate: a page cannot be served from it by anyone but this
        // machine's resolver.
        let own = gethostname::gethostname().into_string().ok().and_then(|name| host_name(&name));
        Self {
            names: configured.chain(ingress).chain(listed).chain(own).collect(),
        }
    }

    /// Whether `authority` (a `Host` header value or request authority) names
    /// this server.
    pub fn allows(&self, authority: &str) -> bool {
        let Some(host) = host_name(authority) else {
            return false;
        };
        // `localhost` and the names under it never leave the machine: a
        // browser resolves them to loopback itself (RFC 6761 §6.3), so no
        // page can rebind them.
        host.parse::<IpAddr>().is_ok()
            || host == "localhost"
            || host.ends_with(".localhost")
            || self.names.contains(&host)
    }
}

/// The host `request` names: its `Host` header, else its target's authority
/// (HTTP/2). `Some(None)` for a `Host` header that is not text, which is
/// refused; `None` when it names none.
fn requested_host(request: &Request) -> Option<Option<&str>> {
    match request.headers().get(header::HOST) {
        Some(value) => Some(value.to_str().ok()),
        None => request.uri().authority().map(|a| Some(a.as_str())),
    }
}

/// Refuse a request whose host this server does not answer to (module docs).
pub async fn host_guard(
    State(allowed): State<Arc<HostAllowList>>,
    request: Request,
    next: Next,
) -> Response {
    match requested_host(&request) {
        None => next.run(request).await,
        Some(Some(host)) if allowed.allows(host) => next.run(request).await,
        Some(host) => {
            tracing::warn!(
                host = host.unwrap_or("<not text>"),
                path = %request.uri().path(),
                "refused a request for a host this server does not answer to"
            );
            misdirected()
        }
    }
}

/// `421` with a problem body naming what to configure, not the host.
fn misdirected() -> Response {
    let mut response = (
        StatusCode::MISDIRECTED_REQUEST,
        axum::Json(serde_json::json!({
            "type": "https://docs.agent-harbor.dev/errors/misdirected-request",
            "title": "Misdirected Request",
            "status": 421,
            "detail": format!(
                "this server does not answer to the host the request names; \
                 a deployment reached under another name lists it in {ALLOWED_HOSTS_ENV} \
                 or configures it as its public base URL"
            ),
        })),
    )
        .into_response();
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/problem+json"),
    );
    response
}

/// Whether `config`'s server checks hosts: a single-user one (module docs).
pub fn applies(config: &ServerConfig) -> bool {
    !matches!(config.deployment_mode, crate::DeploymentMode::MultiTenant)
}

/// `router` behind [`host_guard`] with `config`'s allow-list, on a server the
/// check applies to ([`applies`]): the outermost layer, so it runs before
/// every route and every other middleware.
pub fn guard<S>(router: axum::Router<S>, config: &ServerConfig) -> axum::Router<S>
where
    S: Clone + Send + Sync + 'static,
{
    if !applies(config) {
        return router;
    }
    router.layer(axum::middleware::from_fn_with_state(
        Arc::new(HostAllowList::from_config(config)),
        host_guard,
    ))
}
